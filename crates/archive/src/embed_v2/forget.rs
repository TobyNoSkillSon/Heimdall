//! Forget across both schemes (SPEC §3 "Forget"), inside today's forget transaction (`crate::forget::catalogue`).
//!
//! - v2 items of the forgotten kinds in the range go (a `screen` forget takes the `screen_span` items overlapping it;
//!   an open span counts as ending now), with their `embed_vectors`, queue and line rows; each leaves an
//!   `embed_changes` 'del' row so the search copy drops it.
//! - A blob whose origin item is forgotten (or, `forget_old_vectors`, whose old chunk's embedding went while a v2 row
//!   reused it with `shared_with_old = 1`) loses its other users: their `embed_vectors` rows go and they are queued
//!   (`reason='forget'`) to embed their own inputs. `shared_with_old` blocks only routine deletes, never this.
//! - A blob is then deleted only under the full vector rule (SPEC §3): 768 wide, unit norm, no `chunk_embeddings`
//!   row, no `embed_vectors` row, not in the evidence-named set, all but the norm re-checked inside the `DELETE`. So a
//!   blob goes exactly when no row in either table names it, whichever scheme forgets first. Every blob considered
//!   here came from a removed search row (evidence tensors and speaker vectors are never search rows, so a forget
//!   never even looks at them).
use super::{cleanup, queue};
use anyhow::Result;
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, BTreeSet};

/// Removes the v2 items of `kinds` in `[start_wall_ns, end_wall_ns)` and the blobs only they named (see module doc).
/// Called inside the forget's catalogue transaction.
pub fn forget_range(db: &Connection, start_wall_ns: u64, end_wall_ns: u64, kinds: &[crate::forget::Kind], report: &mut crate::forget::Report) -> Result<()> {
    if !kinds.contains(&crate::forget::Kind::Screen) {
        return Ok(());
    }
    let items: Vec<String> = db
        .prepare(
            "SELECT id FROM main.embed_items WHERE (kind='screen_span' OR ?3) AND start_wall_ns<?2 AND (coalesce(end_wall_ns,9223372036854775807)>?1 OR start_wall_ns>=?1)",
        )?
        .query_map(params![start_wall_ns as i64, end_wall_ns as i64,kinds.contains(&crate::forget::Kind::All)], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    forget_items(db, &items, report)
}

/// Removes `items` (v2 item ids) and their rows, re-queues reusers of a forgotten origin, and deletes the blobs no row
/// names any more under the full rule.
pub fn forget_items(db: &Connection, items: &[String], report: &mut crate::forget::Report) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let forgotten: BTreeSet<&str> = items.iter().map(String::as_str).collect();
    // blob → whether its origin item is among the forgotten.
    let mut blobs: BTreeMap<String, bool> = BTreeMap::new();
    let (mut n_items, mut n_vectors) = (0u64, 0u64);
    for item in items {
        let rows: Vec<(String, String)> = db
            .prepare_cached("SELECT vector_id,origin_item FROM main.embed_vectors WHERE item_id=?1")?
            .query_map([item], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (vector, origin) in rows {
            *blobs.entry(vector).or_default() |= forgotten.contains(origin.as_str());
        }
        n_vectors += db.execute("DELETE FROM main.embed_vectors WHERE item_id=?1", [item])? as u64;
        db.execute("DELETE FROM main.embed_queue WHERE item_id=?1", [item])?;
        db.execute("DELETE FROM main.embed_item_lines WHERE item_id=?1 OR line_id=?1", [item])?;
        let gone = db.execute("DELETE FROM main.embed_items WHERE id=?1", [item])? as u64;
        if gone > 0 {
            db.execute("INSERT INTO main.embed_changes(item_id,op) VALUES(?1,'del')", [item])?;
        }
        n_items += gone;
    }
    report.count("embed_items", n_items, 0);
    report.count("embed_vectors", n_vectors, 0);
    let now = crate::wall_ns();
    let mut queued = 0u64;
    for (vector, origin_forgotten) in &blobs {
        if *origin_forgotten {
            // Reusers of a forgotten item's input: their rows go, they embed their own inputs.
            let users: Vec<(String, String)> = db
                .prepare_cached("SELECT item_id,origin_item FROM main.embed_vectors WHERE vector_id=?1")?
                .query_map([vector], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (user, origin) in users {
                if forgotten.contains(origin.as_str()) {
                    queued += requeue(db, &user, vector, now)?;
                }
            }
        }
    }
    report.count("embed_queued", queued, 0);
    delete_unnamed(db, blobs.keys().cloned().collect(), report)
}

/// The old scheme's half: `vectors` are the blobs whose `chunk_embeddings` rows this forget removed. A v2 row that
/// reused one of them (`shared_with_old = 1`: the old chunk's embedding was its origin) loses it and is queued to
/// embed its own input; then each blob goes under the full rule.
pub fn forget_old_vectors(db: &Connection, vectors: &BTreeSet<String>, report: &mut crate::forget::Report) -> Result<()> {
    if vectors.is_empty() {
        return Ok(());
    }
    let now = crate::wall_ns();
    let mut queued = 0u64;
    // Blobs another old chunk still uses (one scan per batch: `chunk_embeddings` has no index on `vector_id`).
    let mut still_old: BTreeSet<String> = BTreeSet::new();
    let all: Vec<&String> = vectors.iter().collect();
    for part in all.chunks(cleanup::BATCH_IDS) {
        let sql = format!("SELECT DISTINCT vector_id FROM main.chunk_embeddings WHERE vector_id IN ({})", vec!["?"; part.len()].join(","));
        still_old.extend(db.prepare(&sql)?.query_map(rusqlite::params_from_iter(part.iter()), |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?);
    }
    for vector in vectors {
        if still_old.contains(vector) {
            // Another old chunk still uses this picture: the origin is not gone.
            continue;
        }
        let users: Vec<String> = db
            .prepare_cached("SELECT item_id FROM main.embed_vectors WHERE vector_id=?1 AND shared_with_old=1")?
            .query_map([vector], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for user in users {
            queued += requeue(db, &user, vector, now)?;
        }
    }
    report.count("embed_queued", queued, 0);
    delete_unnamed(db, vectors.iter().cloned().collect(), report)
}

/// Drops `item`'s rows naming `vector` and queues it to embed its own input. Returns 1 if a row went.
fn requeue(db: &Connection, item: &str, vector: &str, now: u64) -> Result<u64> {
    let n = db.execute("DELETE FROM main.embed_vectors WHERE item_id=?1 AND vector_id=?2", params![item, vector])?;
    if n == 0 {
        return Ok(0);
    }
    db.execute("INSERT INTO main.embed_changes(item_id,op) VALUES(?1,'del')", [item])?;
    db.execute("DELETE FROM main.embed_queue WHERE item_id=?1", [item])?;
    queue::enqueue(db, item, now, queue::FORGET)?;
    Ok(1)
}

/// Deletes those of `ids` no row in either table names, under the full vector rule (unit norm in Rust; width,
/// `chunk_embeddings`, `embed_vectors` and the evidence-named set inside the `DELETE`). Blobs unnamed but kept by the
/// rule (another width, not unit, evidence-named) are counted as `vectors_kept`.
fn delete_unnamed(db: &Connection, ids: Vec<String>, report: &mut crate::forget::Report) -> Result<()> {
    for part in ids.chunks(cleanup::BATCH_IDS) {
        let mut unit = vec![];
        let mut kept = 0u64;
        {
            let mut stmt = db.prepare_cached("SELECT dimensions,data FROM main.vectors WHERE id=?1")?;
            for id in part {
                let row: Option<(i64, Vec<u8>)> = rusqlite::OptionalExtension::optional(stmt.query_row([id], |r| Ok((r.get(0)?, r.get(1)?))))?;
                match row {
                    Some((d, data)) if cleanup::is_unit(d, &data) => unit.push(id.clone()),
                    Some(_) => {
                        let named: bool = db
                            .prepare_cached("SELECT EXISTS(SELECT 1 FROM main.chunk_embeddings WHERE vector_id=?1) OR EXISTS(SELECT 1 FROM main.embed_vectors WHERE vector_id=?1)")?
                            .query_row([id], |r| r.get(0))?;
                        kept += u64::from(!named);
                    }
                    None => {}
                }
            }
        }
        if !unit.is_empty() {
            let filter = format!("id IN ({}) AND {}", vec!["?"; unit.len()].join(","), cleanup::GUARD_SQL);
            let (count, bytes): (i64, i64) = db.query_row(
                &format!("SELECT count(*),coalesce(sum(length(data)),0) FROM main.vectors WHERE {filter}"),
                rusqlite::params_from_iter(unit.iter()),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let n = db.execute(&format!("DELETE FROM main.vectors WHERE {filter}"), rusqlite::params_from_iter(unit.iter()))?;
            anyhow::ensure!(n as i64 == count, "forget's guarded delete removed {n} rows, counted {count}");
            report.count("vectors", n as u64, bytes as u64);
            // Unnamed by search rows yet kept: only the evidence-named set can hold them.
            let named_by_evidence: i64 = db.query_row(
                &format!("SELECT count(*) FROM main.vectors WHERE id IN ({}) AND id IN (SELECT id FROM main.embed_evidence_named)", vec!["?"; unit.len()].join(",")),
                rusqlite::params_from_iter(unit.iter()),
                |r| r.get(0),
            )?;
            kept += named_by_evidence as u64;
        }
        report.count("vectors_kept", kept, 0);
    }
    Ok(())
}
