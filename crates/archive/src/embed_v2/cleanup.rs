//! The SPEC's approved vector deletions (§0) and the evidence-named set they rest on (§6 A4, A6, B5).
//!
//! `vectors` is shared with the archive: evidence notes store model tensors and speaker embeddings there and name them
//! by id. Every vector delete here requires all of (SPEC §3):
//! - `dimensions = 768`;
//! - unit norm (|n − 1| < 1e-3), checked in Rust on the decoded vector (before the batch, and again inside it);
//! - no `chunk_embeddings` row, no `embed_vectors` row, not in the evidence-named set (`embed_evidence_named`) —
//!   these three and the dimension re-checked inside the same `DELETE` statement;
//! - no evidence written since the set was last brought up to date: each batch's write job first re-scans evidence
//!   newer than the set's cursor (hot rows by id, and every evidence chunk packed since), and its `DELETE` carries
//!   `NOT EXISTS` clauses that make it a no-op if any evidence row or chunk beyond that cursor exists;
//! - (leaked cleanup) only rows that existed when the set's scan started (`rowid <= vector_rowid_bound`), never the
//!   row holding the table's largest rowid (so SQLite never hands a new vector a rowid at or below the bound).
//!
//! Evidence is read in all three places it lives: hot `evidence` rows with their `payloads` body, bodies moved into
//! cold chunks (`packed_payloads` names them), and evidence rows packed into cold chunks (`cold_chunks` kind
//! `evidence`, rows and bodies inside the chunk). Every payload body is scanned byte-wise for 64-hex strings (vector
//! ids are SHA-256 hex): a superset of the `vector_ids` / `*_id` / `*_ids` fields `records.rs` and
//! `bridge/speech.rs` write, independent of payload shape or kind. Those that exist in `vectors` are kept in the set.
//! The set's own check reads the newest 40 `tts_model_output` notes a second, structural way (JSON keys) and requires
//! every vector they name to be in the set.
//!
//! Nothing here touches archive rows: only `vectors` blobs (under the rule above), `chunk_embeddings` rows (B5, old
//! search embeddings only) and the v2 register/set tables.
use super::{params, queue::Writer, state};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// The only width a search vector has (EmbeddingGemma 2). Nothing of another width is ever deleted.
pub const DIMS: i64 = 768;
/// Unit-norm tolerance (SPEC §3).
pub const UNIT_TOLERANCE: f64 = 1e-3;
/// The two unused search copies Toby approved deleting (SPEC §0, approved deletion 2).
pub const UNUSED_COPIES: [&str; 2] = ["a24cb2e2e641d6b8.hvx", "daf818c923fede9f.hvx"];
/// The leaked cleanup starts at least this long after the evidence scan started: a vector written just before the
/// scan whose evidence row is still in a writer queue has landed by then (and the per-batch re-scan reads it).
pub const SETTLE_NS: u64 = 60_000_000_000;
/// Cleanup batch size (SPEC A6: ≤ 2,000 ids).
pub const BATCH_IDS: usize = params::WRITE_ROWS;
/// Old `chunk_embeddings` rows per B5 transaction: each row also fires its change-log trigger and may free one blob,
/// so 500 rows keep a transaction under `WRITE_ROWS` row writes.
pub const OLD_ROWS: usize = 500;

/// Evidence chunks the cold phase scans per commit, and the time after which it commits sooner.
pub const COLD_BATCH: usize = 64;
pub const COLD_BATCH_TIME: std::time::Duration = std::time::Duration::from_millis(500);

/// Register keys of this module (in `embed_v2_state`, beside `state::EVIDENCE_SET`).
const CURSOR: &str = "evidence_set_cursor";
const RESCAN: &str = "evidence_set_rescan";
const CLEANUP_TOTAL: &str = "cleanup_deleted_total";
/// Register: where the A6 scan of `main.vectors` stopped and the counts up to there (`{"dry_run","after","stats"}`).
/// The app's op slices last 5 s; without it every slice began again at rowid 0 and the dry run never finished
/// (9 Dec night pass: 2,000-4,000 counted per slice, then back to zero). `run_op` clears it when a new op id starts.
pub const SCAN: &str = "cleanup_scan_cursor";
/// Register: the op id whose scan `SCAN` holds.
pub const SCAN_OP: &str = "cleanup_scan_op";

/// The rule's SQL part, re-checked inside every delete statement on `main.vectors`.
pub(crate) const GUARD_SQL: &str = "dimensions=768 AND id NOT IN (SELECT vector_id FROM main.chunk_embeddings) AND id NOT IN (SELECT vector_id FROM main.embed_vectors) AND id NOT IN (SELECT id FROM main.embed_evidence_named)";

/// A stop that rolls its batch back and ends the run with `stopped` (not an error of the caller's).
#[derive(Debug)]
struct Stop(String);
impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}
impl std::error::Error for Stop {}
fn stop_of(e: &anyhow::Error) -> Option<String> { e.chain().find_map(|c| c.downcast_ref::<Stop>().map(|s| s.0.clone())) }

/// Every 64-hex run in `body` (lower-cased); a run that is a multiple of 64 long is split into 64-char ids.
pub fn hex_ids(body: &[u8], out: &mut BTreeSet<String>) {
    let n = body.len();
    let mut i = 0;
    while i < n {
        if !body[i].is_ascii_hexdigit() {
            i += 1;
            continue;
        }
        let s = i;
        while i < n && body[i].is_ascii_hexdigit() {
            i += 1;
        }
        let len = i - s;
        if len >= 64 && len % 64 == 0 {
            for k in (s..i).step_by(64) {
                out.insert(String::from_utf8_lossy(&body[k..k + 64]).to_ascii_lowercase());
            }
        }
    }
}

/// Whether a stored vector is 768 wide and of unit norm (|n − 1| < 1e-3). Anything undecodable is not.
pub fn is_unit(dimensions: i64, data: &[u8]) -> bool {
    if dimensions != DIMS {
        return false;
    }
    let Ok(bytes) = zstd::bulk::decompress(data, DIMS as usize * 4) else { return false };
    if bytes.len() != DIMS as usize * 4 {
        return false;
    }
    let mut n = 0f64;
    for c in bytes.chunks_exact(4) {
        let x = f32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f64;
        if !x.is_finite() {
            return false;
        }
        n += x * x;
    }
    (n.sqrt() - 1.0).abs() < UNIT_TOLERANCE
}

// ---------------------------------------------------------------------------------------------------------------
// A4: the evidence-named set
// ---------------------------------------------------------------------------------------------------------------

#[derive(Default, Debug, Clone, serde::Serialize)]
pub struct EvidenceSetStats {
    pub scanned: u64,
    pub max_evidence_id: i64,
    pub named: u64,
    pub complete: bool,
    pub unreadable: u64,
}

/// The `state::EVIDENCE_SET` marker (written only when the scan completed with zero unreadable payloads and the
/// TTS check passed).
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceMarker {
    pub max_evidence_id: i64,
    pub count: u64,
    pub built_wall_ns: u64,
    pub complete: bool,
    #[serde(default)]
    pub started_wall_ns: u64,
    #[serde(default)]
    pub vector_rowid_bound: i64,
    #[serde(default)]
    pub max_chunk_id: i64,
}
pub fn marker(db: &Connection) -> Result<Option<EvidenceMarker>> {
    Ok(state::get(db, state::EVIDENCE_SET)?.and_then(|s| serde_json::from_str(&s).ok()))
}

/// Resumable scan position (register `evidence_set_cursor`).
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
struct Cursor {
    /// "hot" → "cold" → "pinned" → "verify" → "done".
    phase: String,
    after_evidence: i64,
    after_chunk: i64,
    after_payload: String,
    started_wall_ns: u64,
    max_evidence_id: i64,
    vector_rowid_bound: i64,
    scanned: u64,
    unreadable: u64,
}
/// How far the set has been brought up to date since its scan (register `evidence_set_rescan`).
#[derive(Default, Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Rescan {
    /// Every hot evidence row with an id at or below this was read.
    pub evidence: i64,
    /// Every evidence chunk with an id at or below this was read.
    pub chunk: i64,
}
fn rescan_state(db: &Connection) -> Result<Option<Rescan>> {
    Ok(state::get(db, RESCAN)?.and_then(|s| serde_json::from_str(&s).ok()))
}
/// How far the evidence-named set has read (None before a build reached its check).
pub fn rescan_cursor(db: &Connection) -> Result<Option<Rescan>> { rescan_state(db) }
/// A dry run's view of the set: the evidence written since it was brought up to date, read without writing.
/// Returns (the extra named vector ids, the cursor they reach, unreadable payloads).
fn dry_rescan(db: &Connection, root: &Path, m: &EvidenceMarker) -> Result<(HashSet<String>, Rescan, u64)> {
    let mut r = rescan_state(db)?.unwrap_or(Rescan { evidence: m.max_evidence_id, chunk: m.max_chunk_id });
    let mut dec = zstd::bulk::Decompressor::with_dictionary(crate::records::DICTIONARY)?;
    let (f, _) = rescan(db, root, &mut r, usize::MAX >> 1, &mut dec)?;
    Ok((existing(db, &f.ids)?.into_iter().collect(), r, f.unreadable))
}

/// Clears the set, its cursor and its marker (a fresh build next time). Through the writer.
pub fn reset_evidence_set(writer: &dyn Writer) -> Result<()> {
    writer.write(Box::new(|db| {
        db.execute("DELETE FROM main.embed_evidence_named", [])?;
        for k in [CURSOR, RESCAN, state::EVIDENCE_SET] {
            state::clear(db, k)?;
        }
        Ok(())
    }))
}

/// One payload body read from a row of `payloads` (hot or pinned) or a chunk's `payloads` table.
fn decode_body(db: &Connection, root: &Path, id: &str, raw: i64, codec: &str, data: Vec<u8>, dec: &mut zstd::bulk::Decompressor<'_>) -> Option<Vec<u8>> {
    if raw < 0 {
        return None;
    }
    crate::records::payload_body(db, root, id, raw as usize, codec, data, dec).ok()
}

/// What one scan step found.
#[derive(Default)]
struct Found {
    ids: BTreeSet<String>,
    scanned: u64,
    unreadable: u64,
}
impl Found {
    fn merge(&mut self, o: Found) {
        self.ids.extend(o.ids);
        self.scanned += o.scanned;
        self.unreadable += o.unreadable;
    }
}

/// Every payload body and evidence row of one evidence chunk. An undecodable chunk, an undecodable body, or an
/// evidence row whose payload is nowhere (not in the chunk, `payloads` or `packed_payloads`) counts as unreadable.
fn scan_chunk(db: &Connection, root: &Path, chunk: i64, dec: &mut zstd::bulk::Decompressor<'_>) -> Found {
    let mut f = Found::default();
    let tables = match crate::chunks::load(db, root, chunk) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("embedding v2 evidence set: chunk {chunk} unreadable: {e:#}");
            f.unreadable += 1;
            return f;
        }
    };
    let mut in_chunk: HashSet<String> = HashSet::new();
    for (name, cols, rows) in &tables {
        if name != "payloads" {
            continue;
        }
        let col = |n: &str| cols.iter().position(|c| c == n);
        let (Some(data), Some(raw)) = (col("data"), col("raw_bytes")) else {
            f.unreadable += rows.len().max(1) as u64;
            continue;
        };
        let codec = col("codec");
        for row in rows {
            use rusqlite::types::Value as V;
            let id = match &row[0] { V::Text(s) => s.clone(), _ => String::new() };
            let codec = codec.and_then(|c| match &row[c] { V::Text(s) => Some(s.clone()), _ => None }).unwrap_or_else(|| "json-raw-chunk-v1".into());
            let body = match (&row[raw], &row[data]) {
                (V::Integer(n), V::Blob(b)) => decode_body(db, root, &id, *n, &codec, b.clone(), dec),
                _ => None,
            };
            f.scanned += 1;
            match body {
                Some(b) => hex_ids(&b, &mut f.ids),
                None => f.unreadable += 1,
            }
            in_chunk.insert(id);
        }
    }
    for (name, cols, rows) in &tables {
        if name != "evidence" {
            continue;
        }
        let Some(p) = cols.iter().position(|c| c == "payload_id") else {
            f.unreadable += rows.len().max(1) as u64;
            continue;
        };
        for row in rows {
            f.scanned += 1;
            let rusqlite::types::Value::Text(id) = &row[p] else {
                f.unreadable += 1;
                continue;
            };
            if in_chunk.contains(id) {
                continue;
            }
            let known: bool = db
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM main.payloads WHERE id=?1) OR EXISTS(SELECT 1 FROM main.packed_payloads WHERE id=?1)")
                .and_then(|mut s| s.query_row([id], |r| r.get(0)))
                .unwrap_or(false);
            if !known {
                f.unreadable += 1;
            }
        }
    }
    f
}

/// Hot evidence rows after `after` (at most `limit`, ids ≤ `upto`): each body decoded, or found to live in an evidence
/// chunk at or below `chunks_read` (already scanned); a body in a newer chunk is read from it. Returns the last id.
fn scan_hot(db: &Connection, root: &Path, after: i64, upto: i64, limit: usize, chunks_read: i64, dec: &mut zstd::bulk::Decompressor<'_>) -> Result<(Found, i64, usize)> {
    let mut f = Found::default();
    let mut stmt = db.prepare_cached(
        "SELECT e.id,e.payload_id,p.raw_bytes,p.codec,p.data,pp.chunk FROM main.evidence e LEFT JOIN main.payloads p ON p.id=e.payload_id LEFT JOIN main.packed_payloads pp ON pp.id=e.payload_id WHERE e.id>?1 AND e.id<=?2 ORDER BY e.id LIMIT ?3",
    )?;
    type Row = (i64, String, Option<i64>, Option<String>, Option<Vec<u8>>, Option<i64>);
    let rows: Vec<Row> = stmt
        .query_map(params![after, upto, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut last = after;
    let n = rows.len();
    for (id, payload, raw, codec, data, chunk) in rows {
        last = id;
        f.scanned += 1;
        match (raw, codec, data, chunk) {
            (Some(raw), Some(codec), Some(data), _) => match decode_body(db, root, &payload, raw, &codec, data, dec) {
                Some(b) => hex_ids(&b, &mut f.ids),
                None => f.unreadable += 1,
            },
            (_, _, _, Some(c)) => {
                let evidence_chunk: bool = db
                    .prepare_cached("SELECT EXISTS(SELECT 1 FROM main.cold_chunks WHERE id=?1 AND kind='evidence')")?
                    .query_row([c], |r| r.get(0))?;
                if !evidence_chunk {
                    f.unreadable += 1;
                } else if c > chunks_read {
                    match crate::chunks::packed_body(db, root, &payload) {
                        Ok(b) => hex_ids(&b, &mut f.ids),
                        Err(_) => f.unreadable += 1,
                    }
                }
                // c ≤ chunks_read: the chunk's bodies were all scanned.
            }
            _ => f.unreadable += 1,
        }
    }
    Ok((f, last, n))
}

/// Of `ids`, those present in `vectors`.
fn existing(db: &Connection, ids: &BTreeSet<String>) -> Result<Vec<String>> {
    let mut stmt = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM main.vectors WHERE id=?1)")?;
    let mut out = vec![];
    for id in ids {
        if stmt.query_row([id], |r| r.get::<_, bool>(0))? {
            out.push(id.clone());
        }
    }
    Ok(out)
}
fn insert_named(db: &Connection, ids: &[String]) -> Result<()> {
    let mut stmt = db.prepare_cached("INSERT OR IGNORE INTO main.embed_evidence_named(id) VALUES(?1)")?;
    for id in ids {
        stmt.execute([id])?;
    }
    Ok(())
}
/// Writes `ids` into the set (≤ `WRITE_ROWS` per transaction) and `kv` register rows with the last transaction.
fn write_named(writer: &dyn Writer, ids: Vec<String>, kv: Vec<(String, String)>) -> Result<()> {
    let mut parts: Vec<Vec<String>> = ids.chunks(params::WRITE_ROWS).map(|c| c.to_vec()).collect();
    if parts.is_empty() {
        parts.push(vec![]);
    }
    let last = parts.len() - 1;
    for (i, part) in parts.into_iter().enumerate() {
        let kv = if i == last { kv.clone() } else { vec![] };
        writer.write(Box::new(move |db| {
            insert_named(db, &part)?;
            for (k, v) in &kv {
                state::set(db, k, v)?;
            }
            Ok(())
        }))?;
    }
    Ok(())
}

/// Brings the set up to date with evidence written since `r`: every evidence chunk with an id above `r.chunk`, then
/// hot rows above `r.evidence` (at most `limit`). Read-only; returns what to add and advances `r`.
fn rescan(db: &Connection, root: &Path, r: &mut Rescan, limit: usize, dec: &mut zstd::bulk::Decompressor<'_>) -> Result<(Found, bool)> {
    let mut f = Found::default();
    let chunks: Vec<i64> = db
        .prepare_cached("SELECT id FROM main.cold_chunks WHERE kind='evidence' AND id>?1 ORDER BY id")?
        .query_map([r.chunk], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for c in chunks {
        f.merge(scan_chunk(db, root, c, dec));
        r.chunk = c;
    }
    let (hot, last, n) = scan_hot(db, root, r.evidence, i64::MAX, limit, r.chunk, dec)?;
    f.merge(hot);
    r.evidence = last;
    Ok((f, n < limit))
}

/// Re-scans outside any write transaction until the set is within one slice of now (so a batch's in-transaction
/// re-scan is short). Returns the unreadable count (> 0: the set cannot be trusted; callers stop) and whether it
/// caught up (false: `more` paused it).
fn catch_up(root: &Path, db: &Connection, writer: &dyn Writer, more: &mut dyn FnMut() -> bool) -> Result<(u64, bool)> {
    let mut r = rescan_state(db)?.context("evidence set has no rescan cursor")?;
    let mut dec = zstd::bulk::Decompressor::with_dictionary(crate::records::DICTIONARY)?;
    loop {
        let (f, finished) = rescan(db, root, &mut r, params::SLICE_ROWS, &mut dec)?;
        if f.unreadable > 0 {
            return Ok((f.unreadable, false));
        }
        let ids = existing(db, &f.ids)?;
        write_named(writer, ids, vec![(RESCAN.into(), serde_json::to_string(&r)?)])?;
        if finished {
            return Ok((0, true));
        }
        if !more() {
            return Ok((0, false));
        }
    }
}

/// Every vector id the newest `n` hot `tts_model_output` notes name, read structurally: `vector_ids` arrays and
/// any `*_id` / `*_ids` field holding 64-hex strings, anywhere in the payload.
fn tts_named(db: &Connection, root: &Path, n: usize) -> Result<(usize, BTreeSet<String>, u64)> {
    fn walk(v: &Value, key: Option<&str>, out: &mut BTreeSet<String>) {
        let named = key.is_some_and(|k| k == "vector_ids" || k.ends_with("_id") || k.ends_with("_ids"));
        match v {
            Value::String(s) if named && s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) => {
                out.insert(s.to_ascii_lowercase());
            }
            Value::Array(a) => a.iter().for_each(|c| walk(c, key, out)),
            Value::Object(m) => m.iter().for_each(|(k, c)| walk(c, Some(k), out)),
            _ => {}
        }
    }
    let rows: Vec<(String, Option<i64>, Option<String>, Option<Vec<u8>>)> = db
        .prepare("SELECT e.payload_id,p.raw_bytes,p.codec,p.data FROM main.evidence e INDEXED BY evidence_kind_latest LEFT JOIN main.payloads p ON p.id=e.payload_id WHERE e.kind='tts_model_output' ORDER BY e.id DESC LIMIT ?1")?
        .query_map([n as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut dec = zstd::bulk::Decompressor::with_dictionary(crate::records::DICTIONARY)?;
    let (mut out, mut unreadable) = (BTreeSet::new(), 0);
    let notes = rows.len();
    for (id, raw, codec, data) in rows {
        let body = match (raw, codec, data) {
            (Some(raw), Some(codec), Some(data)) => decode_body(db, root, &id, raw, &codec, data, &mut dec),
            _ => crate::chunks::packed_body(db, root, &id).ok(),
        };
        match body.and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
            Some(v) => walk(&v, None, &mut out),
            None => unreadable += 1,
        }
    }
    Ok((notes, out, unreadable))
}

/// The set's own check: (notes read, vectors they name that exist, of those missing from the set, unreadable notes).
pub fn tts_check(db: &Connection, root: &Path) -> Result<(usize, u64, u64, u64)> {
    let (notes, named, unreadable) = tts_named(db, root, 40)?;
    let present = existing(db, &named)?;
    let mut missing = 0;
    let mut stmt = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM main.embed_evidence_named WHERE id=?1)")?;
    for id in &present {
        if !stmt.query_row([id], |r| r.get::<_, bool>(0))? {
            missing += 1;
        }
    }
    Ok((notes, present.len() as u64, missing, unreadable))
}

/// A4: builds the evidence-named set in slices (512 evidence rows or payloads per read; one cold chunk per read),
/// resumable from its cursor. Records `state::EVIDENCE_SET` only when complete with zero unreadable payloads and the
/// newest 40 `tts_model_output` notes' vectors are all in the set. A complete set is returned as is (see
/// `reset_evidence_set` to rebuild); an incomplete finished one is rebuilt from scratch.
pub fn build_evidence_set(root: &Path, db: &Connection, writer: &dyn Writer, more: &mut dyn FnMut() -> bool) -> Result<EvidenceSetStats> {
    if let Some(m) = marker(db)?.filter(|m| m.complete) {
        let c: Cursor = state::get(db, CURSOR)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let named: i64 = db.query_row("SELECT count(*) FROM main.embed_evidence_named", [], |r| r.get(0))?;
        return Ok(EvidenceSetStats { scanned: c.scanned, max_evidence_id: m.max_evidence_id, named: named as u64, complete: true, unreadable: 0 });
    }
    let mut c: Cursor = state::get(db, CURSOR)?.and_then(|s| serde_json::from_str(&s).ok()).filter(|c: &Cursor| c.phase != "done").unwrap_or_default();
    if c.phase.is_empty() {
        // The vector bound first, then the evidence bound: a vector written after the bound is never a cleanup
        // candidate; its evidence row (written after the vector) is above `max_evidence_id` and read by the re-scan.
        let bound: i64 = db.query_row("SELECT coalesce(max(rowid),0) FROM main.vectors", [], |r| r.get(0))?;
        let hot: i64 = db.query_row("SELECT coalesce(max(id),0) FROM main.evidence", [], |r| r.get(0))?;
        let cold: i64 = db.query_row("SELECT coalesce(max(last_id),0) FROM main.cold_chunks WHERE kind='evidence'", [], |r| r.get(0))?;
        c = Cursor { phase: "hot".into(), started_wall_ns: crate::wall_ns(), max_evidence_id: hot.max(cold), vector_rowid_bound: bound, ..Default::default() };
        let cj = serde_json::to_string(&c)?;
        writer.write(Box::new(move |db| {
            db.execute("DELETE FROM main.embed_evidence_named", [])?;
            state::clear(db, state::EVIDENCE_SET)?;
            state::clear(db, RESCAN)?;
            state::set(db, CURSOR, &cj)
        }))?;
    }
    let mut dec = zstd::bulk::Decompressor::with_dictionary(crate::records::DICTIONARY)?;
    let mut last_status = std::time::Instant::now();
    let mut details = json!({});
    let stats = |c: &Cursor, db: &Connection, complete: bool| -> Result<EvidenceSetStats> {
        let named: i64 = db.query_row("SELECT count(*) FROM main.embed_evidence_named", [], |r| r.get(0))?;
        Ok(EvidenceSetStats { scanned: c.scanned, max_evidence_id: c.max_evidence_id, named: named as u64, complete, unreadable: c.unreadable })
    };
    loop {
        if c.phase == "done" {
            break;
        }
        if !more() {
            let s = stats(&c, db, false)?;
            state::write_status(root, "evidence_set", json!({"stats": s, "phase": c.phase, "paused": true}))?;
            return Ok(s);
        }
        let mut found = Found::default();
        match c.phase.as_str() {
            "hot" => {
                // A body that lives in an evidence chunk is read there: the cold phase scans every chunk whole.
                let (f, last, n) = scan_hot(db, root, c.after_evidence, c.max_evidence_id, params::SLICE_ROWS, i64::MAX, &mut dec)?;
                found.merge(f);
                c.after_evidence = last;
                if n < params::SLICE_ROWS {
                    c.phase = "cold".into();
                    c.after_chunk = 0;
                }
            }
            "cold" => {
                // Up to `COLD_BATCH` chunks (or `COLD_BATCH_TIME`) per commit: one commit per chunk held the scan at
                // about 5 chunks a second (9 Dec night: 146 GB left would have taken about 16 hours).
                let started = std::time::Instant::now();
                let mut next: Option<i64> = None;
                for n in 0..COLD_BATCH {
                    if n > 0 && (started.elapsed() >= COLD_BATCH_TIME || !more()) {
                        break;
                    }
                    next = db
                        .query_row("SELECT id FROM main.cold_chunks WHERE kind='evidence' AND id>?1 ORDER BY id LIMIT 1", [c.after_chunk], |r| r.get(0))
                        .optional()?;
                    let Some(id) = next else { break };
                    found.merge(scan_chunk(db, root, id, &mut dec));
                    c.after_chunk = id;
                }
                match next {
                    Some(_) => {}
                    None => {
                        // Bodies `packed_payloads` places in a chunk that is missing or not an evidence chunk.
                        let stray: i64 = db.query_row(
                            "SELECT count(*) FROM (SELECT DISTINCT chunk FROM main.packed_payloads) p WHERE NOT EXISTS(SELECT 1 FROM main.cold_chunks c WHERE c.id=p.chunk AND c.kind='evidence')",
                            [],
                            |r| r.get(0),
                        )?;
                        found.unreadable += stray as u64;
                        c.phase = "pinned".into();
                        c.after_payload = String::new();
                    }
                }
            }
            "pinned" => {
                // Bodies left in `payloads` that no hot evidence row reaches (pinned for cold rows, or orphaned).
                let rows: Vec<(String, bool)> = db
                    .prepare_cached("SELECT id,chunk IS NOT NULL FROM main.payloads WHERE id>?1 ORDER BY id LIMIT ?2")?
                    .query_map(params![c.after_payload, params::SLICE_ROWS as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                let n = rows.len();
                for (id, pinned) in rows {
                    c.after_payload = id.clone();
                    let hot: bool = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM main.evidence WHERE payload_id=?1)")?.query_row([&id], |r| r.get(0))?;
                    if hot && !pinned {
                        continue;
                    }
                    // Moved into a chunk since the slice was read: that chunk is newer than the cold phase's last,
                    // so the re-scan reads it.
                    let Some((raw, codec, data)) = db
                        .prepare_cached("SELECT raw_bytes,codec,data FROM main.payloads WHERE id=?1")?
                        .query_row([&id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Vec<u8>>(2)?)))
                        .optional()?
                    else {
                        continue;
                    };
                    found.scanned += 1;
                    match decode_body(db, root, &id, raw, &codec, data, &mut dec) {
                        Some(b) => hex_ids(&b, &mut found.ids),
                        None => found.unreadable += 1,
                    }
                }
                if n < params::SLICE_ROWS {
                    c.phase = "verify".into();
                }
            }
            "verify" => {
                // Bring the set up to now (evidence written during the scan), then check it.
                let r = Rescan { evidence: c.max_evidence_id, chunk: c.after_chunk };
                if rescan_state(db)?.is_none() {
                    let rj = serde_json::to_string(&r)?;
                    writer.write(Box::new(move |db| state::set(db, RESCAN, &rj)))?;
                }
                let (unreadable, caught_up) = catch_up(root, db, writer, more)?;
                c.unreadable += unreadable;
                if unreadable == 0 && !caught_up {
                    let s = stats(&c, db, false)?;
                    state::write_status(root, "evidence_set", json!({"stats": s, "phase": c.phase, "paused": true}))?;
                    return Ok(s);
                }
                let (notes, vectors, missing, tts_unreadable) = tts_check(db, root)?;
                details = json!({"tts_notes": notes, "tts_vectors": vectors, "tts_missing_from_set": missing, "tts_unreadable": tts_unreadable});
                c.phase = "done".into();
                let complete = c.unreadable == 0 && missing == 0 && tts_unreadable == 0;
                let named: i64 = db.query_row("SELECT count(*) FROM main.embed_evidence_named", [], |r| r.get(0))?;
                let mut kv = vec![(CURSOR.to_string(), serde_json::to_string(&c)?)];
                if complete {
                    let m = EvidenceMarker {
                        max_evidence_id: c.max_evidence_id,
                        count: named as u64,
                        built_wall_ns: crate::wall_ns(),
                        complete: true,
                        started_wall_ns: c.started_wall_ns,
                        vector_rowid_bound: c.vector_rowid_bound,
                        max_chunk_id: c.after_chunk,
                    };
                    kv.push((state::EVIDENCE_SET.to_string(), serde_json::to_string(&m)?));
                }
                write_named(writer, vec![], kv)?;
                let s = stats(&c, db, complete)?;
                state::write_status(root, "evidence_set", json!({"stats": s, "phase": "done", "check": details}))?;
                return Ok(s);
            }
            _ => c.phase = "done".into(),
        }
        c.scanned += found.scanned;
        c.unreadable += found.unreadable;
        let ids = existing(db, &found.ids)?;
        write_named(writer, ids, vec![(CURSOR.into(), serde_json::to_string(&c)?)])?;
        if last_status.elapsed().as_secs() >= 2 {
            last_status = std::time::Instant::now();
            state::write_status(root, "evidence_set", json!({"stats": stats(&c, db, false)?, "phase": c.phase}))?;
        }
    }
    let s = stats(&c, db, false)?;
    state::write_status(root, "evidence_set", json!({"stats": s, "phase": c.phase, "check": details}))?;
    Ok(s)
}

// ---------------------------------------------------------------------------------------------------------------
// The guarded batch delete (every vector delete in this module goes through it)
// ---------------------------------------------------------------------------------------------------------------

/// The unit ids of `ids` (768 wide, |n − 1| < 1e-3 on the decoded vector) and the WHERE clause plus arguments that
/// re-check every other rule. `with_search` false leaves out the `chunk_embeddings` clause (B5's dry run only: it
/// counts what would go once the old rows are gone; never used to delete).
fn guarded_filter(db: &Connection, ids: &[String], vector_rowid_bound: i64, rescan: Rescan, with_search: bool) -> Result<Option<(String, Vec<rusqlite::types::Value>)>> {
    anyhow::ensure!(ids.len() <= BATCH_IDS, "a cleanup batch holds at most {BATCH_IDS} ids");
    let mut unit = Vec::with_capacity(ids.len());
    {
        let mut stmt = db.prepare_cached("SELECT dimensions,data FROM main.vectors WHERE id=?1")?;
        for id in ids {
            if let Some((d, data)) = stmt.query_row([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))).optional()? {
                if is_unit(d, &data) {
                    unit.push(id.clone());
                }
            }
        }
    }
    if unit.is_empty() {
        return Ok(None);
    }
    let guard = if with_search { GUARD_SQL.to_owned() } else { GUARD_SQL.replace("id NOT IN (SELECT vector_id FROM main.chunk_embeddings) AND ", "") };
    let n = unit.len();
    let filter = format!(
        "id IN ({}) AND {guard} AND rowid<=?{} AND rowid<(SELECT max(rowid) FROM main.vectors) AND NOT EXISTS(SELECT 1 FROM main.evidence WHERE id>?{}) AND NOT EXISTS(SELECT 1 FROM main.cold_chunks WHERE kind='evidence' AND id>?{})",
        vec!["?"; n].join(","),
        n + 1,
        n + 2,
        n + 3
    );
    let mut args: Vec<rusqlite::types::Value> = unit.into_iter().map(Into::into).collect();
    args.push(vector_rowid_bound.into());
    args.push(rescan.evidence.into());
    args.push(rescan.chunk.into());
    Ok(Some((filter, args)))
}

/// Deletes those of `ids` that pass the full vector rule, inside the caller's transaction: the unit-norm check in
/// Rust on each decoded vector, then one `DELETE` whose WHERE re-checks the width, `chunk_embeddings`,
/// `embed_vectors`, the evidence-named set, the rowid bound, and that no evidence row (id > `rescan.evidence`) or
/// evidence chunk (id > `rescan.chunk`) exists beyond what the set has read. Returns (deleted, bytes).
pub fn delete_batch(db: &Connection, ids: &[String], vector_rowid_bound: i64, rescan: Rescan) -> Result<(u64, u64)> {
    let Some((filter, args)) = guarded_filter(db, ids, vector_rowid_bound, rescan, true)? else { return Ok((0, 0)) };
    let (count, bytes): (i64, i64) = db.query_row(
        &format!("SELECT count(*),coalesce(sum(length(data)),0) FROM main.vectors WHERE {filter}"),
        rusqlite::params_from_iter(args.iter()),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let deleted = db.execute(&format!("DELETE FROM main.vectors WHERE {filter}"), rusqlite::params_from_iter(args.iter()))?;
    anyhow::ensure!(deleted as i64 == count, "guarded delete removed {deleted} rows, counted {count}");
    Ok((deleted as u64, bytes as u64))
}
/// What `delete_batch` would delete now, read-only (dry runs).
fn count_batch(db: &Connection, ids: &[String], vector_rowid_bound: i64, rescan: Rescan, with_search: bool) -> Result<(u64, u64)> {
    let Some((filter, args)) = guarded_filter(db, ids, vector_rowid_bound, rescan, with_search)? else { return Ok((0, 0)) };
    let (count, bytes): (i64, i64) = db.query_row(
        &format!("SELECT count(*),coalesce(sum(length(data)),0) FROM main.vectors WHERE {filter}"),
        rusqlite::params_from_iter(args.iter()),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((count as u64, bytes as u64))
}

/// The in-transaction part of a batch: re-scan the evidence tail into the set, then `delete_batch`, asserting that
/// no row of another width went. Returns (deleted, bytes, non-768 deleted).
fn guarded_job(db: &Connection, root: &Path, ids: &[String], bound: i64) -> Result<(u64, u64, u64)> {
    let mut r = rescan_state(db)?.context("evidence set has no rescan cursor")?;
    let mut dec = zstd::bulk::Decompressor::with_dictionary(crate::records::DICTIONARY)?;
    let (f, _) = rescan(db, root, &mut r, usize::MAX >> 1, &mut dec)?;
    if f.unreadable > 0 {
        return Err(Stop(format!("{} unreadable evidence payloads written since the set was built", f.unreadable)).into());
    }
    insert_named(db, &existing(db, &f.ids)?)?;
    state::set(db, RESCAN, &serde_json::to_string(&r)?)?;
    // Only the batch's own ids can go, so counting other widths among them is the same check without reading the
    // whole table twice inside the writer's transaction (review finding 5, 8 Dec).
    let other_sql = format!("SELECT count(*) FROM main.vectors WHERE dimensions<>768 AND id IN ({})", vec!["?"; ids.len().max(1)].join(","));
    let other = |db: &Connection| -> Result<i64> {
        if ids.is_empty() { return Ok(0); }
        Ok(db.query_row(&other_sql, rusqlite::params_from_iter(ids.iter()), |r| r.get(0))?)
    };
    let before = other(db)?;
    let (n, bytes) = delete_batch(db, ids, bound, r)?;
    let after = other(db)?;
    if after != before {
        return Err(Stop(format!("ALERT: {} vectors of another width went in one batch; rolled back", before - after)).into());
    }
    Ok((n, bytes, (before - after) as u64))
}

// ---------------------------------------------------------------------------------------------------------------
// A6: leaked search vectors
// ---------------------------------------------------------------------------------------------------------------

#[derive(Default, Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct CleanupStats {
    pub candidates: u64,
    pub deleted: u64,
    pub bytes: u64,
    pub skipped_not_unit: u64,
    pub skipped_named: u64,
    pub non768_deleted: u64,
    pub batches: u64,
    pub dry_run: bool,
    pub stopped: Option<String>,
    pub done: bool,
}

/// Every vector id `chunk_embeddings` names, read in slices (a pre-filter only; the delete re-checks).
fn search_vector_ids(db: &Connection) -> Result<HashSet<String>> {
    let mut out = HashSet::new();
    let mut after = (String::new(), String::new(), String::new());
    loop {
        let rows: Vec<(String, String, String, String)> = db
            .prepare_cached("SELECT chunk_id,model_id,model_version,vector_id FROM main.chunk_embeddings WHERE (chunk_id,model_id,model_version)>(?1,?2,?3) ORDER BY chunk_id,model_id,model_version LIMIT ?4")?
            .query_map(params![after.0, after.1, after.2, params::SLICE_ROWS as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let n = rows.len();
        for (c, m, v, id) in rows {
            out.insert(id);
            after = (c, m, v);
        }
        if n < params::SLICE_ROWS {
            return Ok(out);
        }
    }
}

/// A6: deletes leaked 768-wide unit vectors no search table and no evidence names (SPEC §0 approved deletion 1).
/// Refuses unless the evidence set is complete. Candidates are read in rowid slices up to the set's rowid bound;
/// batches of ≤ 2,000 go through the writer, each re-scanning new evidence first and re-checking every rule inside
/// its `DELETE`. `expected` (≈173,104): stops at the first batch that would take the running total above
/// `expected × 1.01` (that batch rolled back). Dry run: counts what would go now, deletes nothing. The running total
/// persists across resumed runs (`cleanup_deleted_total`).
pub fn cleanup_leaked(root: &Path, db: &Connection, writer: &dyn Writer, dry_run: bool, expected: Option<u64>, more: &mut dyn FnMut() -> bool) -> Result<CleanupStats> {
    let mut st = CleanupStats { dry_run, ..Default::default() };
    let finish = |st: &CleanupStats, extra: Value| -> Result<()> {
        let mut v = serde_json::to_value(st)?;
        v["expected"] = json!(expected);
        v["extra"] = extra;
        state::write_status(root, "cleanup", v)
    };
    let Some(m) = marker(db)?.filter(|m| m.complete) else {
        st.stopped = Some("refused: the evidence-named set is not complete".into());
        finish(&st, Value::Null)?;
        return Ok(st);
    };
    if crate::wall_ns() < m.started_wall_ns.saturating_add(SETTLE_NS) {
        st.stopped = Some("refused: the evidence set's scan started under a minute ago; run again shortly".into());
        finish(&st, Value::Null)?;
        return Ok(st);
    }
    let prior: u64 = if dry_run { 0 } else { state::get(db, CLEANUP_TOTAL)?.and_then(|s| s.parse().ok()).unwrap_or(0) };
    st.deleted = prior;
    // Resume where the last slice of this op stopped (only batches that ran are behind the cursor).
    let saved = state::get(db, SCAN)?
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v["dry_run"] == json!(dry_run))
        .and_then(|v| Some((v["after"].as_i64()?, serde_json::from_value::<CleanupStats>(v["stats"].clone()).ok()?)));
    let mut after = 0i64;
    if let Some((a, saved)) = saved {
        after = a;
        st = CleanupStats { dry_run, stopped: None, done: false, deleted: if dry_run { saved.deleted } else { prior }, ..saved };
    }
    if !dry_run {
        let (unreadable, caught_up) = catch_up(root, db, writer, more)?;
        if unreadable > 0 || !caught_up {
            st.stopped = Some(if unreadable > 0 { format!("stopped: {unreadable} unreadable evidence payloads written since the set was built") } else { "paused".into() });
            finish(&st, Value::Null)?;
            return Ok(st);
        }
    }
    let (extra_named, dry_cursor) = if dry_run {
        let (extra, r, unreadable) = dry_rescan(db, root, &m)?;
        if unreadable > 0 {
            st.stopped = Some(format!("stopped: {unreadable} unreadable evidence payloads written since the set was built"));
            finish(&st, Value::Null)?;
            return Ok(st);
        }
        (extra, r)
    } else {
        (HashSet::new(), Rescan::default())
    };
    let search = search_vector_ids(db)?;
    let bound = m.vector_rowid_bound;
    let mut batch: Vec<String> = Vec::with_capacity(BATCH_IDS);
    let cursor = |st: &CleanupStats, after: i64| -> Result<String> { Ok(serde_json::to_string(&json!({"dry_run": dry_run, "after": after, "stats": st}))?) };
    let run = |st: &mut CleanupStats, batch: &mut Vec<String>, after: i64| -> Result<bool> {
        if batch.is_empty() {
            // Nothing pending: the cursor alone moves past the rows read (a long stretch of kept rows still counts).
            let c = cursor(st, after)?;
            writer.write(Box::new(move |db| state::set(db, SCAN, &c)))?;
            return Ok(true);
        }
        let ids = std::mem::take(batch);
        let (n, bytes, other) = if dry_run {
            let (n, b) = count_batch(db, &ids, bound, dry_cursor, true)?;
            if let Some(e) = expected {
                if (st.deleted + n) as f64 > e as f64 * 1.01 {
                    st.stopped = Some(format!("drift: {} would exceed expected {e} by more than 1% at batch {}", st.deleted + n, st.batches + 1));
                    return Ok(false);
                }
            }
            (n, b, 0)
        } else {
            let out = Arc::new(Mutex::new((0u64, 0u64, 0u64)));
            let (o, r, total, pre) = (out.clone(), root.to_path_buf(), st.deleted, st.clone());
            let job = writer.write(Box::new(move |db| {
                let (n, bytes, other) = guarded_job(db, &r, &ids, bound)?;
                if let Some(e) = expected {
                    if (total + n) as f64 > e as f64 * 1.01 {
                        return Err(Stop(format!("drift: {} would exceed expected {e} by more than 1%; batch rolled back", total + n)).into());
                    }
                }
                state::set(db, CLEANUP_TOTAL, &(total + n).to_string())?;
                // The cursor moves in the same transaction as the delete.
                let mut at = pre.clone();
                (at.deleted, at.bytes, at.non768_deleted, at.batches) = (total + n, at.bytes + bytes, at.non768_deleted + other, at.batches + 1);
                state::set(db, SCAN, &serde_json::to_string(&json!({"dry_run": false, "after": after, "stats": at}))?)?;
                *o.lock().unwrap() = (n, bytes, other);
                Ok(())
            }));
            if let Err(e) = job {
                match stop_of(&e) {
                    Some(why) => {
                        st.stopped = Some(why);
                        return Ok(false);
                    }
                    None => return Err(e),
                }
            }
            let v = *out.lock().unwrap();
            v
        };
        st.deleted += n;
        st.bytes += bytes;
        st.non768_deleted += other;
        st.batches += 1;
        if dry_run {
            let c = cursor(st, after)?;
            writer.write(Box::new(move |db| state::set(db, SCAN, &c)))?;
        }
        let mut v = serde_json::to_value(&*st)?;
        v["expected"] = json!(expected);
        state::write_status(root, "cleanup", v)?;
        Ok(true)
    };
    let mut go = true;
    'scan: loop {
        if !more() {
            // The batch so far runs before the pause, so the cursor covers every row this slice read.
            if run(&mut st, &mut batch, after)? {
                st.stopped = Some("paused".into());
            }
            go = false;
            break;
        }
        let rows: Vec<(i64, String, i64, Vec<u8>)> = db
            .prepare_cached("SELECT rowid,id,dimensions,data FROM main.vectors WHERE rowid>?1 AND rowid<=?2 ORDER BY rowid LIMIT ?3")?
            .query_map(params![after, bound, params::SLICE_ROWS as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let n = rows.len();
        for (rowid, id, dims, data) in rows {
            after = rowid;
            if dims != DIMS || search.contains(&id) {
                continue;
            }
            let v2: bool = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM main.embed_vectors WHERE vector_id=?1)")?.query_row([&id], |r| r.get(0))?;
            if v2 {
                continue;
            }
            let named: bool = db.prepare_cached("SELECT EXISTS(SELECT 1 FROM main.embed_evidence_named WHERE id=?1)")?.query_row([&id], |r| r.get(0))?;
            if named || extra_named.contains(&id) {
                st.skipped_named += 1;
                continue;
            }
            if !is_unit(dims, &data) {
                st.skipped_not_unit += 1;
                continue;
            }
            st.candidates += 1;
            batch.push(id);
            if batch.len() >= BATCH_IDS && !run(&mut st, &mut batch, after)? {
                go = false;
                break 'scan;
            }
        }
        if n < params::SLICE_ROWS {
            break;
        }
    }
    if go && run(&mut st, &mut batch, after)? {
        st.done = true;
        writer.write(Box::new(|db| state::clear(db, SCAN)))?;
        if let Some(e) = expected {
            if (st.deleted as f64) < e as f64 * 0.99 {
                st.stopped = Some(format!("finished below expected: {} deleted, expected {e} (more than 1% short)", st.deleted));
            }
        }
    }
    // The TTS check reads every note: only once the scan is through, not at the end of every 5 s slice.
    let extra = if st.done {
        let (notes, vectors, missing, _) = tts_check(db, root)?;
        let resolve: u64 = {
            let (_, named, _) = tts_named(db, root, 40)?;
            named.len() as u64 - existing(db, &named)?.len() as u64
        };
        json!({"tts_notes": notes, "tts_vectors_present": vectors, "tts_missing_from_set": missing, "tts_vectors_not_resolving": resolve})
    } else {
        Value::Null
    };
    finish(&st, extra)?;
    Ok(st)
}

// ---------------------------------------------------------------------------------------------------------------
// The two unused search copies, and the old copy (B5)
// ---------------------------------------------------------------------------------------------------------------

/// The folder holding the `.hvx` search copies (as `vector_index::cache_file`): `HEIMDALL_VECTOR_CACHE`, else
/// `<root>/vector-cache`. None when copies are off.
pub fn copy_dir(root: &Path) -> Option<PathBuf> {
    match std::env::var("HEIMDALL_VECTOR_CACHE") {
        Ok(v) if v == "off" => None,
        Ok(v) if !v.is_empty() => Some(PathBuf::from(v)),
        _ => Some(root.join("vector-cache")),
    }
}
/// A copy's file name, as `vector_index::Key::file_name` computes it for the index at `index_path` (test
/// `the_copy_name_matches_vector_index` checks the two agree).
pub fn copy_file_name(index_path: &Path, model_id: &str, model_version: &str, dimensions: usize) -> String {
    let db = index_path.canonicalize().unwrap_or_else(|_| index_path.to_owned());
    let digest = crate::hash(format!("{model_id}\0{model_version}\0{dimensions}\0{}", db.display()).as_bytes());
    format!("{}.hvx", &digest[..16])
}
/// File names of the copies of every model key the index holds embeddings for (old and v2 tables).
fn current_copy_names(root: &Path) -> Result<BTreeSet<String>> {
    let index = root.join(crate::store::INDEX);
    let mut out = BTreeSet::new();
    if !index.is_file() {
        return Ok(out);
    }
    let db = crate::store::read_index(root)?;
    for sql in ["SELECT DISTINCT model_id,model_version,dimensions FROM main.chunk_embeddings", "SELECT DISTINCT model_id,model_version,dimensions FROM main.embed_vectors"] {
        let keys: Vec<(String, String, i64)> = match db.prepare(sql) {
            Ok(mut s) => s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?,
            Err(e) if e.to_string().contains("no such table") => vec![],
            Err(e) => return Err(e.into()),
        };
        for (m, v, d) in keys {
            out.insert(copy_file_name(&index, &m, &v, d as usize));
        }
    }
    Ok(out)
}

/// Deletes the two unused search copies (`UNUSED_COPIES`) from the copy folder, refusing (deleting neither) if
/// either name equals a current key's file (`current_key_files`, plus every key the index itself holds). Returns
/// each deleted (or, in a dry run, deletable) file's name and bytes. Absent files are left out.
pub fn delete_unused_copies(root: &Path, current_key_files: &[String], dry_run: bool) -> Result<Vec<(String, u64)>> {
    let dir = copy_dir(root).context("search copies are off (HEIMDALL_VECTOR_CACHE=off): nothing to delete")?;
    let mut current: BTreeSet<String> = current_key_files.iter().map(|f| Path::new(f).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| f.clone())).collect();
    current.extend(current_copy_names(root)?);
    for name in UNUSED_COPIES {
        anyhow::ensure!(!current.contains(name), "refused: {name} is a current key's search copy; nothing deleted");
    }
    let mut out = vec![];
    for name in UNUSED_COPIES {
        let path = dir.join(name);
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        anyhow::ensure!(meta.is_file(), "refused: {} is not a plain file", path.display());
        if !dry_run {
            std::fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))?;
        }
        out.push((name.to_owned(), meta.len()));
    }
    state::write_status(root, "unused_copies", json!({"dry_run": dry_run, "files": out}))?;
    Ok(out)
}

// ---------------------------------------------------------------------------------------------------------------
// B5: old search vectors
// ---------------------------------------------------------------------------------------------------------------

#[derive(Default, Debug, Clone, serde::Serialize)]
pub struct DeleteOldStats {
    pub embeddings_deleted: u64,
    pub vectors_deleted: u64,
    pub bytes: u64,
    pub non768_deleted: u64,
    pub v2_blobs_deleted: u64,
    /// Rows of the old index's change log and error table (derived bookkeeping only the old copy and old passes read).
    pub log_rows_deleted: u64,
    pub dry_run: bool,
    pub refused: Option<String>,
    pub done: bool,
}

/// B5: deletes the old scheme's `chunk_embeddings` rows (embedding rows only; never `timeline_chunks` or any archive
/// row) in transactions of `OLD_ROWS`, each also deleting the blobs those rows named under the full vector rule (a
/// blob still named by `embed_vectors`, e.g. a `shared_with_old` reuse, or by evidence, stays), then the old `.hvx`
/// copy. Refuses unless v2 is on (search answers from v2 alone whenever it is) and the evidence set is complete.
/// Toby, 9 Dec 01:18, after the blind 50-question comparison: "we are keeping the new way, so we can get rid of the old
/// indexes"; the verify-pass gate went with that. Paused by `more` (resumable: `done` false).
pub fn delete_old(root: &Path, db: &Connection, writer: &dyn Writer, dry_run: bool, more: &mut dyn FnMut() -> bool) -> Result<DeleteOldStats> {
    let mut st = DeleteOldStats { dry_run, ..Default::default() };
    let refuse = |st: &mut DeleteOldStats, why: String| -> Result<DeleteOldStats> {
        st.refused = Some(why);
        state::write_status(root, "delete_old", serde_json::to_value(&*st)?)?;
        Ok(st.clone())
    };
    if state::t_cut(db)?.is_none() {
        return refuse(&mut st, "refused: no T_cut".into());
    }
    // The backfill reuses old vectors (`source::old_vector`): deleting them first would send every reuse back to the
    // model (review of 260e5b9d). It used to wait through the verify gate.
    let backfill_due: i64 = db.query_row("SELECT count(*) FROM main.embed_queue WHERE retired=0 AND reason='backfill'", [], |r| r.get(0))?;
    if backfill_due > 0 {
        return refuse(&mut st, format!("refused: the backfill still has {backfill_due} items due"));
    }
    let Some(m) = marker(db)?.filter(|m| m.complete) else {
        return refuse(&mut st, "refused: the evidence-named set is not complete".into());
    };
    let index = root.join(crate::store::INDEX);
    let keys: Vec<(String, String, i64)> = db
        .prepare("SELECT DISTINCT model_id,model_version,dimensions FROM main.chunk_embeddings")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    // The old copy's file: remembered before its rows go (the register keeps it across a resumed run).
    let mut old_files: BTreeSet<String> = state::get(db, "delete_old_copy_files")?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    old_files.extend(keys.iter().map(|(m, v, d)| copy_file_name(&index, m, v, *d as usize)));
    if dry_run {
        st.embeddings_deleted = db.query_row("SELECT count(*) FROM main.chunk_embeddings", [], |r| r.get::<_, i64>(0))? as u64;
        let (extra, r, unreadable) = dry_rescan(db, root, &m)?;
        if unreadable > 0 {
            return refuse(&mut st, format!("stopped: {unreadable} unreadable evidence payloads written since the set was built"));
        }
        let ids: Vec<String> = search_vector_ids(db)?.into_iter().filter(|id| !extra.contains(id)).collect();
        let (mut n, mut b) = (0, 0);
        for part in ids.chunks(BATCH_IDS) {
            let (pn, pb) = count_batch(db, part, i64::MAX, r, false)?;
            n += pn;
            b += pb;
        }
        st.vectors_deleted = n;
        st.log_rows_deleted = db.query_row("SELECT (SELECT count(*) FROM main.chunk_embedding_changes)+(SELECT count(*) FROM main.chunk_embedding_errors)", [], |r| r.get::<_, i64>(0))? as u64;
        st.bytes = b + copy_bytes(root, &old_files);
        st.done = true;
        state::write_status(root, "delete_old", serde_json::to_value(&st)?)?;
        return Ok(st);
    }
    let (unreadable, caught_up) = catch_up(root, db, writer, more)?;
    if unreadable > 0 {
        return refuse(&mut st, format!("stopped: {unreadable} unreadable evidence payloads written since the set was built"));
    }
    if !caught_up {
        state::write_status(root, "delete_old", serde_json::to_value(&st)?)?;
        return Ok(st);
    }
    {
        let fj = serde_json::to_string(&old_files)?;
        writer.write(Box::new(move |db| state::set(db, "delete_old_copy_files", &fj)))?;
    }
    loop {
        if !more() {
            state::write_status(root, "delete_old", serde_json::to_value(&st)?)?;
            return Ok(st);
        }
        let rows: Vec<(String, String, String, String)> = db
            .prepare_cached("SELECT chunk_id,model_id,model_version,vector_id FROM main.chunk_embeddings ORDER BY chunk_id,model_id,model_version LIMIT ?1")?
            .query_map([OLD_ROWS as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if rows.is_empty() {
            break;
        }
        let out = Arc::new(Mutex::new((0u64, 0u64, 0u64, 0u64, 0u64)));
        let (o, r) = (out.clone(), root.to_path_buf());
        let job = writer.write(Box::new(move |db| {
            let ids: Vec<String> = rows.iter().map(|x| x.3.clone()).collect::<BTreeSet<_>>().into_iter().collect();
            let v2_named = |db: &Connection| -> Result<i64> {
                let list = vec!["?"; ids.len()].join(",");
                Ok(db.query_row(
                    &format!("SELECT count(*) FROM main.vectors WHERE id IN ({list}) AND id IN (SELECT vector_id FROM main.embed_vectors)"),
                    rusqlite::params_from_iter(ids.iter()),
                    |r| r.get(0),
                )?)
            };
            let v2_before = v2_named(db)?;
            let mut gone = 0u64;
            let mut del = db.prepare_cached("DELETE FROM main.chunk_embeddings WHERE chunk_id=?1 AND model_id=?2 AND model_version=?3 AND vector_id=?4")?;
            for (c, mo, v, id) in &rows {
                gone += del.execute(params![c, mo, v, id])? as u64;
            }
            drop(del);
            let (n, bytes, other) = guarded_job(db, &r, &ids, i64::MAX)?;
            let v2_after = v2_named(db)?;
            if v2_after != v2_before {
                return Err(Stop(format!("ALERT: {} blobs named by embed_vectors went; rolled back", v2_before - v2_after)).into());
            }
            *o.lock().unwrap() = (gone, n, bytes, other, (v2_before - v2_after) as u64);
            Ok(())
        }));
        if let Err(e) = job {
            match stop_of(&e) {
                Some(why) => return refuse(&mut st, why),
                None => return Err(e),
            }
        }
        let (gone, n, bytes, other, v2) = *out.lock().unwrap();
        if gone == 0 {
            return refuse(&mut st, "stopped: a batch of old embedding rows did not delete (changed under it)".into());
        }
        st.embeddings_deleted += gone;
        st.vectors_deleted += n;
        st.bytes += bytes;
        st.non768_deleted += other;
        st.v2_blobs_deleted += v2;
        state::write_status(root, "delete_old", serde_json::to_value(&st)?)?;
    }
    // Every old row is gone: the old copy goes. (Its name is the old scheme's formula; the v2 key's copy carries its
    // scheme in its name, lane "search". Were they ever equal, the v2 copy is derived and rebuilds from SQLite.)
    if let Some(dir) = copy_dir(root) {
        for name in &old_files {
            let path = dir.join(name);
            if let Ok(meta) = std::fs::symlink_metadata(&path) {
                if meta.is_file() {
                    std::fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))?;
                    st.bytes += meta.len();
                }
            }
        }
    }
    // The old index's change log and error rows go last, in short transactions (each row deleted above left one
    // change row behind through its trigger). Resumable: a paused run comes back here once no old row is left.
    loop {
        if !more() {
            state::write_status(root, "delete_old", serde_json::to_value(&st)?)?;
            return Ok(st);
        }
        let out = Arc::new(Mutex::new(0u64));
        let o = out.clone();
        writer.write(Box::new(move |db| {
            let n = db.execute(&format!("DELETE FROM main.chunk_embedding_changes WHERE seq IN (SELECT seq FROM main.chunk_embedding_changes LIMIT {BATCH_IDS})"), [])?
                + db.execute(&format!("DELETE FROM main.chunk_embedding_errors WHERE (chunk_id,model_id,model_version) IN (SELECT chunk_id,model_id,model_version FROM main.chunk_embedding_errors LIMIT {BATCH_IDS})"), [])?;
            *o.lock().unwrap() = n as u64;
            Ok(())
        }))?;
        let n = *out.lock().unwrap();
        if n == 0 {
            break;
        }
        st.log_rows_deleted += n;
    }
    st.done = true;
    let (notes, vectors, missing, _) = tts_check(db, root)?;
    let mut v = serde_json::to_value(&st)?;
    v["tts_notes"] = json!(notes);
    v["tts_vectors_present"] = json!(vectors);
    v["tts_missing_from_set"] = json!(missing);
    state::write_status(root, "delete_old", v)?;
    Ok(st)
}
fn copy_bytes(root: &Path, names: &BTreeSet<String>) -> u64 {
    let Some(dir) = copy_dir(root) else { return 0 };
    names.iter().filter_map(|n| std::fs::symlink_metadata(dir.join(n)).ok()).filter(|m| m.is_file()).map(|m| m.len()).sum()
}
