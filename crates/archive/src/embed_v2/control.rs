//! The conductor's control path (docs/embedding-v2.md): the app's settings block `embedding_v2`, applied without a
//! restart, and the night ops it starts, each run once per op id inside the app (its writer, its one worker).
//!
//! - `apply`: the parameters in force, the `T_cut` flip (A8) and which op is pending. Pure decision plus register
//!   writes through the archive writer; no model, no media. v2 is the only search index (Toby, 9 Dec 01:18: "we are
//!   keeping the new way, so we can get rid of the old indexes"): there is no rollback to the old index and no search
//!   switch; search reads v2 alone whatever the register says.
//! - `run_op`: one slice of a night op (A4, A6, B1, B2, B3, B5, status). Resumable: the app calls it again while it
//!   answers `"state":"running"`; after a restart an unfinished projection or backfill resumes under its id, any
//!   other op only when re-issued with a new id.
//! - `live_tick`: live projection plus one warm burst while `T_cut` is set (the app's embedding thread).
//! - `status`: counts the conductor reads, also written to `<root>/embedding-v2/status.json` (`steps.status`).
//!
//! On by default: with no block and no stored `T_cut`, `apply` flips v2 on when the embedder sends media in memory
//! (the SPEC §0 gate); otherwise it stays dark and writes nothing.
use super::{backfill, cleanup, params, presence, project, queue, source, state, verify, Embedder, Kind};
use anyhow::{bail, Context, Result};
use rusqlite::{params as sql, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// Register key of the last op id accepted (an op runs once per id; a re-issued op needs a new id, except that an
/// unfinished `RESUMABLE` op resumes after a restart).
pub const LAST_OP_ID: &str = "last_op_id";
/// Ops that resume after a restart under the same id while unfinished: they only add rows and replay as no-ops, or
/// (`reclaim`) delete nothing and carry on from the file as it is.
pub const RESUMABLE: [&str; 3] = ["project", "backfill", "reclaim"];
/// The ops the block's `op.name` may name (docs/embedding-v2.md).
pub const OPS: [&str; 9] = ["evidence_set", "cleanup", "delete_copies", "project", "backfill", "verify", "delete_old", "reclaim", "status"];

/// One night op as the block names it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Op {
    pub id: String,
    pub name: String,
    /// Cleanup, delete_copies and delete_old: true (the default) counts and deletes nothing.
    pub dry_run: Option<bool>,
    /// Cleanup: the count the dry run reported; a real run refuses without it and stops on drift.
    pub expected: Option<u64>,
    /// Verify: the A3 backup's `heimdall.sqlite` (opened read-only, immutable).
    pub backup: Option<String>,
    /// Verify: the questions file.
    pub questions: Option<String>,
}
impl Op {
    pub fn dry_run(&self) -> bool { self.dry_run.unwrap_or(true) }
}

/// The settings block, read leniently (a missing key takes its default; unknown keys are ignored here, the app keeps
/// them in the file).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Block {
    /// Obsolete since v2 became the only index: `false` with v2 on is refused (there is no old index to go back to).
    /// Dark, any block flips v2 on once the media gate holds; only `true` reports why it could not.
    pub on: Option<bool>,
    pub allow_file_media: bool,
    /// Obsolete (search reads v2 alone); accepted and ignored so an older block still parses.
    pub search_all_v2: bool,
    pub params: Value,
    pub params_file: Option<String>,
    pub op: Option<Op>,
}
impl Block {
    pub fn parse(v: &Value) -> Result<Block> {
        if v.is_null() { return Ok(Block::default()); }
        serde_json::from_value(v.clone()).context("embedding_v2 block")
    }
}

/// What one `apply` did.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Applied {
    /// `T_cut` after this apply (None: v2 dark).
    pub t_cut: Option<u64>,
    pub flipped_on: bool,
    /// The parameters now in force differ from the defaults by these keys (after mapping).
    pub params: Value,
    /// Keys of `params_file` with no mapping (ignored, reported).
    pub unknown_param_keys: Vec<String>,
    /// Refusals and errors (also in the status JSON's `steps.apply.errors`).
    pub errors: Vec<String>,
    /// A new op to run once (its id is already recorded as `last_op_id`).
    pub op: Option<Op>,
}

/// Maps the night check's `params.json` (lab/embedding-v2-night/<date>/make_params.py) to `Params` keys. Only its
/// top-level tunables and `reuse_thresholds` are read: `chunk_s`, `detector_mode`, `dhash_D`,
/// `reuse_thresholds.{dhash_max_bits,grid_changed_cells_under_pct}`, `screen_floor`, `sound_floor`, `sound_only_on`,
/// `mic_gate_on`; a key already named as in `Params` is taken as is. Diagnostics (`verifications`, `titles_result`,
/// `gate`, `failed`, ...) are never read as tunables (their nested `mode`/`D` values are replay rows, not the pick).
/// Null values (a step that did not run or did not pick) leave the default. Returns the overrides and the top-level keys
/// it ignored (reported in status).
pub fn map_params_file(doc: &Value) -> (Map<String, Value>, Vec<String>) {
    let known: std::collections::HashSet<String> = serde_json::to_value(params::Params::default())
        .ok()
        .and_then(|v| v.as_object().map(|o| o.keys().cloned().collect()))
        .unwrap_or_default();
    let mut out = Map::new();
    let mut ignored = vec![];
    let Some(o) = doc.as_object() else { return (out, vec!["<not an object>".into()]) };
    for (k, v) in o {
        if v.is_null() { continue; }
        let mapped: Option<(&str, Value)> = match k.as_str() {
            k if known.contains(k) => Some((k, v.clone())),
            "chunk_s" => v.as_f64().map(|s| ("chunk_ns", json!((s * 1e9).round() as u64))),
            "detector_mode" => Some(("detector", v.clone())),
            "dhash_D" => Some(("dhash_bits", v.clone())),
            "sound_only_on" => Some(("sound_only", v.clone())),
            "mic_gate_on" => Some(("mic_gate", v.clone())),
            "reuse_thresholds" => {
                if let Some(r) = v.as_object() {
                    if let Some(b) = r.get("dhash_max_bits").filter(|x| !x.is_null()) { out.insert("reuse_dhash_bits".into(), b.clone()); }
                    if let Some(p) = r.get("grid_changed_cells_under_pct").and_then(Value::as_f64) { out.insert("reuse_grid_fraction".into(), json!(p / 100.0)); }
                }
                None
            }
            _ => { ignored.push(k.clone()); None }
        };
        if let Some((key, value)) = mapped { out.insert(key.to_owned(), value); }
    }
    (out, ignored)
}

/// The night check's verdict when the block names its `params_file`: `Some(reason)` unless its `gate` is `"pass"`.
/// No file named: no verdict here (the conductor owns the gate).
fn night_gate_failed(block: &Block) -> Option<String> {
    let file = block.params_file.as_ref()?;
    let doc: Value = match std::fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
        Some(d) => d,
        None => return Some(format!("{file} unreadable")),
    };
    if doc["gate"] == "pass" { return None; }
    Some(format!("gate {} blocking {}", doc["gate"], doc["blocking"]))
}

/// The overrides of a block: `params_file` (mapped) first, then the block's own `params` on top.
fn overrides(block: &Block) -> Result<(Value, Vec<String>)> {
    let mut merged = Map::new();
    let mut unknown = vec![];
    if let Some(file) = &block.params_file {
        let bytes = std::fs::read(file).with_context(|| format!("embedding_v2.params_file {file}"))?;
        let doc: Value = serde_json::from_slice(&bytes).with_context(|| format!("embedding_v2.params_file {file} is not JSON"))?;
        let (m, u) = map_params_file(&doc);
        merged.extend(m);
        unknown = u;
    }
    match &block.params {
        Value::Null => {}
        Value::Object(o) => merged.extend(o.clone()),
        _ => bail!("embedding_v2.params must be an object"),
    }
    Ok((if merged.is_empty() { Value::Null } else { Value::Object(merged) }, unknown))
}

/// Close the old side's open screen states at the flip (SPEC §4 "Cutover seam"): the newest state of each display
/// that is still open is closed where it ends, so the old projection never extends it past `T_cut`. Inside the
/// writer's transaction. Returns how many were closed.
pub(crate) fn close_old_open_screens(db: &Connection, t_cut: u64) -> Result<u64> {
    // Open states are the newest of their display; a day back covers any live one (the recorder flushes every 5 s).
    let since = t_cut.saturating_sub(crate::DAY_NS) as i64;
    let open: Vec<(i64, String, i64)> = db
        .prepare("SELECT session,source,max(end_ns) FROM main.timeline_chunks WHERE kind='screen' AND start_wall_ns>=?1 AND coalesce(json_extract(details,'$.closed'),0)=0 GROUP BY session,source")?
        .query_map([since], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut closed = 0;
    for (session, source, end) in open {
        match source.strip_prefix("display:").and_then(|n| n.parse::<u32>().ok()) {
            Some(display) => crate::timeline::recording::stop(db, session, display)?,
            None => crate::timeline::screen_stop(db, session, &source, end.max(0) as u64)?,
        }
        closed += 1;
    }
    Ok(closed)
}

/// The flip (A8): sets `T_cut` to `now_wall` once (a concurrent flip keeps its own), closes the screens still open
/// under the old projection and the v2 items open at the cut. Returns the stored `T_cut`.
fn flip_on(root: &Path, writer: &dyn queue::Writer, db: &Connection, now_wall: u64) -> Result<Option<u64>> {
    let t = now_wall;
    // The process flag first (the old projection tests it before reading the register), so every projection job the
    // writer runs after the flip's transaction sees T_cut.
    state::cache_t_cut(root, Some(t));
    let flipped = writer.write(Box::new(move |db| {
        if state::t_cut(db)?.is_none() {
            state::set(db, state::T_CUT, &t.to_string())?;
            close_old_open_screens(db, t)?;
        }
        Ok(())
    }));
    if let Err(e) = flipped {
        state::cache_t_cut(root, None);
        return Err(e);
    }
    let t_cut = state::t_cut(db)?;
    state::cache_t_cut(root, t_cut);
    if let Some(t) = t_cut {
        project::close_at_cut(db, writer, t)?;
    }
    Ok(t_cut)
}

fn set_register(writer: &dyn queue::Writer, key: &'static str, value: Option<String>) -> Result<()> {
    writer.write(Box::new(move |db| match &value {
        Some(v) => state::set(db, key, v),
        None => state::clear(db, key),
    }))
}

/// Apply a settings block (`Value::Null`: no block). `media_in_memory` is the embedder adapter's
/// `in_memory_media()`. Register writes go through `writer`; reads open the index at `root`.
pub fn apply(root: &Path, writer: &dyn queue::Writer, block: &Value, media_in_memory: bool, now_wall: u64) -> Result<Applied> {
    let mut out = Applied::default();
    if block.is_null() {
        // No block: v2 flips on by itself once the media gate holds; with T_cut stored nothing is written.
        let db = crate::store::open(root)?;
        out.t_cut = state::t_cut(&db)?;
        if out.t_cut.is_none() && media_in_memory {
            out.t_cut = flip_on(root, writer, &db, now_wall)?;
            out.flipped_on = out.t_cut.is_some();
            write_apply_status(root, &out)?;
        }
        state::cache_t_cut(root, out.t_cut);
        return Ok(out);
    }
    let parsed = Block::parse(block);
    let block = match parsed {
        Ok(b) => b,
        Err(e) => {
            // A malformed block changes nothing (T_cut and op stay as they are).
            out.errors.push(format!("{e:#}"));
            let db = crate::store::open(root)?;
            out.t_cut = state::t_cut(&db)?;
            state::cache_t_cut(root, out.t_cut);
            write_apply_status(root, &out)?;
            return Ok(out);
        }
    };
    // Parameters: invalid ones are rejected and the previous set stays in force.
    match overrides(&block).and_then(|(o, unknown)| params::set_overrides(&o).map(|_| (o, unknown))) {
        Ok((o, unknown)) => { out.params = o; out.unknown_param_keys = unknown; }
        Err(e) => out.errors.push(format!("params rejected (previous kept): {e:#}")),
    }
    let db = crate::store::open(root)?;
    let stored = state::t_cut(&db)?;
    let mut t_cut = stored;
    match stored {
        None => {
            if let Some(why) = night_gate_failed(&block) {
                out.errors.push(format!("T_cut refused: the night check failed ({why}); SPEC §4 Night A step 2: v2 stops"));
            } else if !media_in_memory && !block.allow_file_media {
                // Only a block that asks for v2 hears why it stays dark; any other block stays dark quietly, as no block.
                if block.on == Some(true) { out.errors.push("T_cut refused: the embedder sends media through temporary files (SPEC §0 gate); install the in-memory media path or set allow_file_media".into()); }
            } else {
                t_cut = flip_on(root, writer, &db, now_wall)?;
                out.flipped_on = t_cut.is_some();
            }
        }
        Some(_) => {
            if block.on == Some(false) {
                out.errors.push("on:false refused: v2 is the only search index; there is no old index to go back to".into());
            }
            state::cache_t_cut(root, stored);
        }
    }
    out.t_cut = t_cut;
    // Op: a new id runs once. A projection or backfill whose last slice left it unfinished (`running`, `waiting`)
    // resumes while v2 stays on, so a restart does not end it (8 Dec: backfill b2-3 stopped at the 18:41 install and
    // its rows drained only through the live lane until it was re-issued under a new id at 19:41). Both only add rows
    // and replay from where they are; every other op still needs a new id to run again.
    if let Some(op) = block.op.clone().filter(|o| !o.id.trim().is_empty()) {
        let last = state::get(&db, LAST_OP_ID)?;
        if last.as_deref() == Some(op.id.as_str()) {
            if out.t_cut.is_some() && RESUMABLE.contains(&op.name.as_str()) {
                let step = &state::read_status(root)["steps"][op.name.as_str()];
                if step["op_id"] == json!(op.id) && matches!(step["state"].as_str(), Some("running" | "waiting")) {
                    out.op = Some(op);
                }
            }
        } else {
            set_register(writer, LAST_OP_ID, Some(op.id.clone()))?;
            if OPS.contains(&op.name.as_str()) {
                out.op = Some(op);
            } else {
                let step = if op.name.is_empty() { "op".to_owned() } else { op.name.clone() };
                state::write_status(root, &step, json!({"op_id":op.id,"state":"refused","started_wall_ns":now_wall,"stats":{},"error":format!("unknown op {:?}; one of {}", op.name, OPS.join(", "))}))?;
            }
        }
    }
    write_apply_status(root, &out)?;
    Ok(out)
}
fn write_apply_status(root: &Path, out: &Applied) -> Result<()> {
    state::write_status(root, "apply", json!({
        "state": if out.errors.is_empty() { "done" } else { "refused" },
        "t_cut_wall_ns": out.t_cut, "flipped_on": out.flipped_on, "params": out.params, "params_in_force": serde_json::to_value(params::current())?,
        "unknown_param_keys": out.unknown_param_keys, "errors": out.errors, "pending_op": out.op.as_ref().map(|o| &o.id),
        "updated_wall_ns": crate::wall_ns(),
    }))
}
/// Whether the stored verify result passed for this `T_cut`.
pub fn verified_for(db: &Connection, t_cut: u64) -> Result<bool> {
    Ok(state::verified(db)?.is_some_and(|v| v["pass"] == json!(true) && v["t_cut_wall_ns"].as_u64() == Some(t_cut)))
}

/// Startup with the app's writer: cache `T_cut` and close v2 items whose owner process is gone. Returns `T_cut`.
pub fn startup(root: &Path, writer: &dyn queue::Writer) -> Result<Option<u64>> {
    let db = crate::store::open(root)?;
    let t = state::t_cut(&db)?;
    state::cache_t_cut(root, t);
    if t.is_some() {
        project::close_orphans(&db, writer)?;
    }
    Ok(t)
}
/// Caches a stored `T_cut` before anything projects (the app calls it at launch, before capture and the embedding
/// thread start), so the old projection's seam guards and the old passes see v2 on from the first write even if the
/// embedding thread's `startup` is late or fails (review finding 4, 8 Dec). Read-only; a dark archive caches nothing.
pub fn prime(root: &Path) -> Result<Option<u64>> {
    if !crate::store::exists(root) { return Ok(None); }
    let db = crate::store::read_index(root)?;
    let t = state::t_cut(&db)?;
    state::cache_t_cut(root, t);
    Ok(t)
}
/// Clean shutdown while v2 is on: the held pieces and open runs flush.
pub fn shutdown(root: &Path, writer: &dyn queue::Writer, now_wall: u64) -> Result<u64> {
    if state::cached_t_cut(root).is_none() { return Ok(0); }
    let db = crate::store::open(root)?;
    project::flush_tails(&db, writer, now_wall)
}

/// The search-copy side file of the old key (`vector_index::Key::file_name`, private there: same digest).
pub fn current_key_files(root: &Path) -> Vec<String> {
    let db_path = root.join(crate::store::INDEX);
    let db = db_path.canonicalize().unwrap_or(db_path);
    let m = crate::embedding::model();
    let digest = crate::hash(format!("{}\0{}\0{}\0{}", m.id, m.version, m.dimensions, db.display()).as_bytes());
    vec![format!("{}.hvx", &digest[..16])]
}

/// Process-wide `vectors_replaced` metric since launch (live bursts and backfill); SPEC: stays zero except the one
/// allowed words re-embed.
static VECTORS_REPLACED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub fn vectors_replaced() -> u64 { VECTORS_REPLACED.load(std::sync::atomic::Ordering::Relaxed) }

/// Add `part`'s numbers into `total` (booleans and strings take the newest value).
fn accumulate(total: &mut Value, part: &Value) {
    let (Some(t), Some(p)) = (total.as_object_mut(), part.as_object()) else { *total = part.clone(); return };
    for (k, v) in p {
        match (t.get(k).and_then(Value::as_u64), v.as_u64()) {
            (Some(a), Some(b)) if !v.is_boolean() => { t.insert(k.clone(), json!(a + b)); }
            _ => { t.insert(k.clone(), v.clone()); }
        }
    }
}
fn done_of(stats: &Value, stopped: bool) -> bool { stats.get("done").and_then(Value::as_bool).unwrap_or(!stopped) }
/// Whether a slice moved anything (any counter above zero). A slice that did not (an outage, a query holding the
/// worker) ends the op's turn instead of spinning.
/// Whether a slice moved anything. `batches` alone is not progress: a batch that hit a worker outage counts one
/// (review finding 2, 8 Dec: an outage made the backfill loop spin).
fn progressed(stats: &Value) -> bool {
    stats.as_object().is_some_and(|o| o.iter().any(|(k, v)| k != "queued_left" && k != "batches" && !v.is_boolean() && v.as_u64().is_some_and(|n| n > 0)))
}
/// The state of a slice that stopped: `running` when it was cut short (call again soon), `waiting` when it found
/// nothing to do yet (backoff, a reuse source not committed, an outage): the caller waits its normal tick.
fn paused(stopped: bool) -> String { if stopped { "running".into() } else { "waiting".into() } }

/// Run one slice of `op`. Returns (and writes under `steps.<op.name>`) `{"op_id","state","started_wall_ns","stats",
/// "error"}` with state `running` (call again), `done`, `failed` or `refused`. `embedder` is needed by `backfill`
/// only; `embed_query` by `verify` only. `more` false ends the slice (stop, yield to live work or a query).
pub fn run_op(
    root: &Path,
    writer: &dyn queue::Writer,
    embedder: Option<&mut dyn Embedder>,
    op: &Op,
    more: &mut dyn FnMut() -> bool,
    embed_query: &mut dyn FnMut(&str) -> Result<Vec<f32>>,
) -> Result<Value> {
    let now = crate::wall_ns();
    let previous = state::read_status(root)["steps"][op.name.as_str()].clone();
    let resumed = previous["op_id"] == json!(op.id) && (previous["state"] == "running" || previous["state"] == "waiting");
    let started = if resumed { previous["started_wall_ns"].as_u64().unwrap_or(now) } else { now };
    let mut stats = if resumed { previous["stats"].clone() } else { json!({}) };
    if !resumed {
        state::write_status(root, &op.name, json!({"op_id":op.id,"state":"running","started_wall_ns":started,"stats":{},"error":null,"dry_run":op.dry_run()}))?;
    }
    let stopped = std::cell::Cell::new(false);
    let mut slice = || { let m = more(); if !m { stopped.set(true); } m };
    let outcome: Result<(String, Value, Option<String>)> = (|| {
        if !OPS.contains(&op.name.as_str()) {
            return Ok(("refused".into(), json!({}), Some(format!("unknown op {:?}", op.name))));
        }
        let db = crate::store::open(root)?;
        let t_cut = state::t_cut(&db)?;
        let needs_cut = matches!(op.name.as_str(), "project" | "backfill" | "verify" | "delete_old");
        let Some(t) = t_cut.or(if needs_cut { None } else { Some(0) }) else {
            return Ok(("refused".into(), json!({}), Some(format!("{} needs v2 on (T_cut set)", op.name))));
        };
        match op.name.as_str() {
            "evidence_set" => {
                let s = serde_json::to_value(cleanup::build_evidence_set(root, &db, writer, &mut slice)?)?;
                Ok((state_of(done_of(&s, stopped.get())), s, None))
            }
            "cleanup" => {
                if !op.dry_run() {
                    if op.expected.is_none() {
                        return Ok(("refused".into(), json!({}), Some("a real cleanup needs `expected` (the dry run's count)".into())));
                    }
                    let set = state::get(&db, state::EVIDENCE_SET)?.and_then(|s| serde_json::from_str::<Value>(&s).ok());
                    if set.as_ref().is_none_or(|v| v["complete"] != json!(true)) {
                        return Ok(("refused".into(), json!({}), Some("the evidence-named set is not complete (run evidence_set first)".into())));
                    }
                }
                // A new op scans from the start; the same op's next slice carries on from the cursor. The cursor's owner
                // is its own register: `steps.cleanup` loses its op id whenever a slice changes nothing (review of
                // 0b64cf51), so the status file cannot say whether this op is the one that left the cursor.
                if state::get(&db, cleanup::SCAN_OP)?.as_deref() != Some(op.id.as_str()) {
                    set_register(writer, cleanup::SCAN, None)?;
                    set_register(writer, cleanup::SCAN_OP, Some(op.id.clone()))?;
                }
                let s = serde_json::to_value(cleanup::cleanup_leaked(root, &db, writer, op.dry_run(), op.expected, &mut slice)?)?;
                let done = done_of(&s, stopped.get());
                // A drift or an unreadable payload ends the op instead of retrying every slice (review of 0b64cf51);
                // a pause or "run again shortly" carries on, an incomplete evidence set is a refusal.
                match s["stopped"].as_str() {
                    Some(why) if !done && why != "paused" && !why.contains("run again shortly") => {
                        let state = if why.starts_with("refused") { "refused" } else { "failed" };
                        Ok((state.into(), s.clone(), Some(why.to_owned())))
                    }
                    _ => Ok((state_of(done), s, None)),
                }
            }
            "delete_copies" => {
                let current = current_key_files(root);
                let deleted = cleanup::delete_unused_copies(root, &current, op.dry_run())?;
                let freed: u64 = deleted.iter().map(|(_, b)| *b).sum();
                Ok(("done".into(), json!({"current_key_files":current,"files":deleted.iter().map(|(f,b)|json!({"file":f,"bytes":b})).collect::<Vec<_>>(),"freed_bytes":freed,"done":true}), None))
            }
            "project" => {
                loop {
                    let s = serde_json::to_value(project::project_history(&db, writer, t, &mut slice)?)?;
                    accumulate(&mut stats, &s);
                    if done_of(&s, stopped.get()) { return Ok(("done".into(), stats.clone(), None)); }
                    if stopped.get() || !progressed(&s) { return Ok((paused(stopped.get()), stats.clone(), None)); }
                }
            }
            "backfill" => {
                let Some(embedder) = embedder else {
                    return Ok(("refused".into(), json!({}), Some("backfill needs the embedder (runs inside the app only)".into())));
                };
                if !embedder.in_memory_media() {
                    return Ok(("refused".into(), json!({}), Some("backfill refuses on the file media path (SPEC §0 gate)".into())));
                }
                if stats.get("initial_queue").is_none() { stats["initial_queue"] = json!(backfill::queued(&db)?); }
                let mut src = source::ArchiveSource::new(root);
                loop {
                    let b = backfill::backfill(&db, writer, &mut *embedder, &mut src, &mut slice)?;
                    VECTORS_REPLACED.fetch_add(b.vectors_replaced, std::sync::atomic::Ordering::Relaxed);
                    let s = serde_json::to_value(&b)?;
                    accumulate(&mut stats, &s);
                    // A gauge, not a counter. Summing successive queue lengths inflates the ETA.
                    stats["queued_left"] = json!(b.queued_left);
                    if let Some(why) = b.refused { return Ok(("refused".into(), stats.clone(), Some(why))); }
                    if b.done { return Ok(("done".into(), stats.clone(), None)); }
                    if stopped.get() || !progressed(&s) { return Ok((paused(stopped.get()), stats.clone(), None)); }
                }
            }
            "verify" => {
                let (Some(backup), Some(questions)) = (op.backup.as_deref(), op.questions.as_deref()) else {
                    return Ok(("refused".into(), json!({}), Some("verify needs `backup` and `questions` (absolute paths)".into())));
                };
                let (backup, questions) = (PathBuf::from(backup), PathBuf::from(questions));
                let live = root.join(crate::store::INDEX);
                if !backup.is_absolute() || !questions.is_absolute() || !backup.is_file() || !questions.is_file() {
                    return Ok(("refused".into(), json!({}), Some("verify: `backup` and `questions` must be existing absolute files".into())));
                }
                if backup.canonicalize().ok() == live.canonicalize().ok() {
                    return Ok(("refused".into(), json!({}), Some("verify: `backup` is the live index, not the A3 backup".into())));
                }
                let r = verify::verify(root, &db, writer, &backup, &questions, embed_query)?;
                let v = serde_json::to_value(&r)?;
                let text = v.to_string();
                set_register(writer, state::VERIFIED, Some(text))?;
                Ok(("done".into(), v, None))
            }
            "delete_old" => {
                // Toby, 9 Dec 01:18: the new way stays and the old indexes go; B5 no longer waits for the verify pass
                // or a search switch. `cleanup::delete_old` still refuses without the complete evidence-named set.
                loop {
                    let s = serde_json::to_value(cleanup::delete_old(root, &db, writer, op.dry_run(), &mut slice)?)?;
                    accumulate(&mut stats, &s);
                    // A refusal ends the op (it used to wait and retry every tick).
                    if let Some(why) = s["refused"].as_str() { return Ok(("refused".into(), stats.clone(), Some(why.to_owned()))); }
                    if done_of(&s, stopped.get()) { return Ok(("done".into(), stats.clone(), None)); }
                    if stopped.get() || !progressed(&s) { return Ok((paused(stopped.get()), stats.clone(), None)); }
                }
            }
            "reclaim" => {
                // Gives the index's free pages back to the disk after the night's deletes (Toby, 9 Dec: "reclaim the
                // space"), `RECLAIM_PAGES` per writer job so live writers wait at most one short job. Routine compaction
                // keeps free pages for reuse (bug note 2026-12-08T00-06-09 item 4); this runs only when the conductor
                // asks. Deletes nothing: SQLite moves live pages forward and truncates the file.
                let page: i64 = db.query_row("PRAGMA page_size", [], |r| r.get(0))?;
                loop {
                    if !slice() { return Ok((paused(true), stats.clone(), None)); }
                    let out = std::sync::Arc::new(std::sync::Mutex::new((0i64, 0i64)));
                    let o = out.clone();
                    writer.write(Box::new(move |db| {
                        let before: i64 = db.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
                        crate::store::reclaim(db, crate::store::RECLAIM_PAGES)?;
                        let after: i64 = db.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
                        *o.lock().unwrap() = (before - after, after);
                        Ok(())
                    }))?;
                    let (freed, left) = *out.lock().unwrap();
                    accumulate(&mut stats, &json!({"pages_freed": freed.max(0), "bytes_freed": freed.max(0) * page}));
                    stats["free_pages_left"] = json!(left);
                    if left == 0 { return Ok(("done".into(), stats.clone(), None)); }
                    // Review of 524014d0: a file never put in incremental mode frees nothing; that is not done.
                    if freed <= 0 {
                        return Ok(("failed".into(), stats.clone(), Some(format!("incremental_vacuum freed nothing with {left} free pages left; the file needs auto_vacuum=2"))));
                    }
                }
            }
            "status" => Ok(("done".into(), counts(&db)?, None)),
            _ => unreachable!(),
        }
    })();
    let (st, stats, error) = match outcome {
        Ok(x) => x,
        Err(e) => ("failed".into(), stats, Some(format!("{e:#}"))),
    };
    let v = json!({"op_id":op.id,"state":st,"started_wall_ns":started,"updated_wall_ns":crate::wall_ns(),"stats":stats,"error":error,"dry_run":op.dry_run()});
    // An unfinished slice that changed nothing rewrites the status at most once a minute (review finding 3: a waiting
    // op rewrote status.json ten times a second all night).
    let unchanged = (st == "running" || st == "waiting") && previous["op_id"] == json!(op.id) && previous["state"] == json!(st)
        && previous["stats"] == v["stats"] && crate::wall_ns().saturating_sub(previous["updated_wall_ns"].as_u64().unwrap_or(0)) < 60_000_000_000;
    if !unchanged { state::write_status(root, &op.name, v.clone())?; }
    Ok(v)
}
fn state_of(done: bool) -> String { if done { "done".into() } else { "running".into() } }

/// The counts the conductor reads: items and vectors per kind, the queue, `T_cut`, the switch, the verified marker,
/// the evidence set and `vectors_replaced`.
fn counts(db: &Connection) -> Result<Value> {
    let mut items = Map::new();
    let mut vectors = Map::new();
    for k in Kind::ALL {
        let n: i64 = db.query_row("SELECT count(*) FROM main.embed_items WHERE kind=?1", [k.name()], |r| r.get(0))?;
        items.insert(k.name().into(), json!(n));
        let v: i64 = db.query_row("SELECT count(*) FROM main.embed_vectors v JOIN main.embed_items i ON i.id=v.item_id WHERE i.kind=?1", [k.name()], |r| r.get(0))?;
        vectors.insert(k.name().into(), json!(v));
    }
    let now = crate::wall_ns() as i64;
    let (due, waiting, retired): (i64, i64, i64) = db.query_row(
        "SELECT coalesce(sum(retired=0 AND ready_wall_ns<=?1),0),coalesce(sum(retired=0 AND ready_wall_ns>?1),0),coalesce(sum(retired<>0),0) FROM main.embed_queue",
        [now],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let open: i64 = db.query_row("SELECT count(*) FROM main.embed_items WHERE state='open'", [], |r| r.get(0))?;
    let old: i64 = db.query_row("SELECT count(*) FROM main.chunk_embeddings", [], |r| r.get(0))?;
    let t = state::t_cut(db)?;
    Ok(json!({
        "items": items, "vectors": vectors, "open_items": open,
        "queue": {"due": due, "waiting": waiting, "retired": retired},
        "old_chunk_embeddings": old,
        "t_cut_wall_ns": t,
        "verified": state::verified(db)?, "verified_for_t_cut": t.map(|t| verified_for(db, t)).transpose()?.unwrap_or(false),
        "evidence_set": state::get(db, state::EVIDENCE_SET)?.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
        "last_op_id": state::get(db, LAST_OP_ID)?,
        "vectors_replaced": vectors_replaced(),
        "params": serde_json::to_value(params::current())?,
        "done": true,
    }))
}

/// Current counts, also written to the status JSON (`steps.status`).
pub fn status(root: &Path) -> Result<Value> {
    let db = crate::store::open(root)?;
    let v = counts(&db)?;
    state::write_status(root, "status", json!({"op_id":null,"state":"done","started_wall_ns":crate::wall_ns(),"stats":v,"error":null}))?;
    Ok(v)
}

thread_local! {
    /// The live source per archive (it keeps each display's recent anchor fingerprints between ticks).
    static SOURCES: std::cell::RefCell<std::collections::HashMap<PathBuf, source::ArchiveSource>> = Default::default();
    static LAST_LIVE_STATUS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
/// The frame probe for the detector's dHash (`params::Detector::And/Or`). Merge point: the source lane's
/// `ArchiveFrames` over the archive's frame decoder.
fn frame_probe(_root: &Path) -> Option<Box<dyn super::FrameProbe>> { None }

/// One live tick while `T_cut` is set: project new items (spans, chunks, lines, commands after `T_cut`), then one
/// warm burst of due items. Returns `{"project":..,"burst":..}`; `{"off":true}` while v2 is dark. The live status is
/// written at most once a minute and only when something happened.
pub fn live_tick(
    root: &Path,
    writer: &dyn queue::Writer,
    embedder: &mut dyn Embedder,
    presence: &mut dyn presence::Presence,
    now_wall: u64,
    more: &mut dyn FnMut() -> bool,
) -> Result<Value> {
    let Some(t) = state::cached_t_cut(root) else { return Ok(json!({"off":true})) };
    let db = crate::store::open(root)?;
    let mut probe = frame_probe(root);
    let probe_ref: Option<&mut dyn super::FrameProbe> = match probe.as_mut() { Some(p) => Some(&mut **p), None => None };
    let projected = project::project_live(&db, writer, t, now_wall, presence, probe_ref)?;
    let burst = SOURCES.with(|s| {
        let mut s = s.borrow_mut();
        let src = s.entry(root.to_owned()).or_insert_with(|| source::ArchiveSource::new(root));
        queue::run_burst(&db, writer, embedder, src, &mut || crate::wall_ns(), false, more)
    })?;
    VECTORS_REPLACED.fetch_add(burst.vectors_replaced as u64, std::sync::atomic::Ordering::Relaxed);
    let v = json!({"project": serde_json::to_value(&projected)?, "burst": serde_json::to_value(&burst)?});
    let busy = burst.batches + burst.reused + burst.skipped + burst.failed + burst.folded > 0 || burst.outage.is_some()
        || serde_json::to_value(&projected)?.as_object().is_some_and(|o| o.values().any(|x| x.as_u64().is_some_and(|n| n > 0)));
    let last = LAST_LIVE_STATUS.with(|c| c.get());
    if busy && now_wall.saturating_sub(last) >= 60_000_000_000 {
        LAST_LIVE_STATUS.with(|c| c.set(now_wall));
        state::write_status(root, "live", json!({"state":"running","updated_wall_ns":now_wall,"last_tick":v,"vectors_replaced":vectors_replaced()}))?;
    }
    Ok(v)
}

/// The id of the last op accepted (tests, status).
pub fn last_op_id(db: &Connection) -> Result<Option<String>> {
    Ok(db.query_row("SELECT value FROM main.embed_v2_state WHERE key=?1", sql![LAST_OP_ID], |r| r.get(0)).optional()?)
}
