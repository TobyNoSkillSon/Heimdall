//! The v2 register (`embed_v2_state`): `T_cut` and the verified-pass marker. Small, updated in
//! place. Also the status JSON the conductor reads.
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::Path;

/// Wall ns of the hard cut (SPEC §4 "Cutover seam"). Absent: v2 is dark and today's path runs unchanged.
pub const T_CUT: &str = "t_cut_wall_ns";
/// Host ns per session at the cut is derived from blocks/segments; the wall value is the authority.
/// JSON of the last verify pass (B3), kept for the record; nothing waits on it since v2 became the only index.
pub const VERIFIED: &str = "verified";
/// JSON `{"max_evidence_id":..,"count":..,"built_wall_ns":..,"complete":true}` once the evidence-named set is built.
pub const EVIDENCE_SET: &str = "evidence_set";

pub fn get(db: &Connection, key: &str) -> Result<Option<String>> {
    Ok(db.query_row("SELECT value FROM main.embed_v2_state WHERE key=?1", [key], |r| r.get(0)).optional()?)
}
pub fn set(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.execute("INSERT INTO main.embed_v2_state(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, value])?;
    Ok(())
}
pub fn clear(db: &Connection, key: &str) -> Result<()> {
    db.execute("DELETE FROM main.embed_v2_state WHERE key=?1", [key])?;
    Ok(())
}
/// `T_cut` if v2 is on. A database without the v2 tables (an old index opened read-only) is dark.
pub fn t_cut(db: &Connection) -> Result<Option<u64>> {
    match get(db, T_CUT) {
        Ok(v) => Ok(v.and_then(|s| s.parse().ok())),
        Err(e) if format!("{e:#}").contains("no such table") => Ok(None),
        Err(e) => Err(e),
    }
}
pub fn verified(db: &Connection) -> Result<Option<Value>> {
    Ok(get(db, VERIFIED)?.and_then(|s| serde_json::from_str(&s).ok()))
}

/// Process-wide cache of `T_cut` per index path, so hot paths (the old projection's writes, the embedder loop) test
/// a flag instead of reading the register. Set by `control` at apply time and at startup.
fn cache() -> &'static std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, u64>> {
    static C: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, u64>>> = std::sync::OnceLock::new();
    C.get_or_init(Default::default)
}
pub fn cache_t_cut(root: &Path, t_cut: Option<u64>) {
    let mut c = cache().lock().unwrap();
    match t_cut {
        Some(t) => { c.insert(root.to_owned(), t); }
        None => { c.remove(root); }
    }
}
/// The cached `T_cut` of the archive at `root` (None: dark).
pub fn cached_t_cut(root: &Path) -> Option<u64> { cache().lock().unwrap().get(root).copied() }
/// Whether any archive in this process has v2 on (the old projection checks it before writing retired kinds).
pub fn any_on() -> bool { !cache().lock().unwrap().is_empty() }

/// The status file the conductor reads: `<root>/embedding-v2/status.json`. Each step merges its own object under
/// its name (`steps.<name>`), plus top-level `t_cut_wall_ns`, `updated_wall_ns`.
pub fn write_status(root: &Path, step: &str, value: Value) -> Result<()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _g = LOCK.lock().unwrap();
    let dir = super::files_dir(root);
    crate::private_dir(&dir)?;
    let path = dir.join("status.json");
    let mut doc: Value = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({}));
    if !doc.is_object() { doc = json!({}); }
    if !doc["steps"].is_object() { doc["steps"] = json!({}); }
    doc["steps"][step] = value;
    doc["updated_wall_ns"] = json!(crate::wall_ns());
    doc["t_cut_wall_ns"] = json!(cached_t_cut(root));
    let tmp = dir.join("status.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&doc)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}
pub fn read_status(root: &Path) -> Value {
    std::fs::read(super::files_dir(root).join("status.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null)
}
