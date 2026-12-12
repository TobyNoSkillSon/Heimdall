//! B3: v2 search verified against the old index as it stood at `T_cut` (the backup, opened read-only and immutable).
//!
//! Each question runs against the old index (exact cosine over the backup's `chunk_embeddings`, as today's
//! `timeline::search` scores them, every old kind for spoken questions) and against v2. A hit matches a target when it
//! is the same utterance (lines; an audio chunk through the lines linked to it) or overlaps the target's wall range.
//!
//! Pass (SPEC B3, with N2's criteria):
//! - spoken: v2 top 10 within 3 questions of the old index on the spoken set (`v2_top10 + 3 >= old_top10`);
//! - long lines: the right piece (same utterance and overlapping the answer's range) in v2's top 10 at least as often
//!   as the whole-line vector finds the line in the old index, within 3 (`long_line_v2 + 3 >= long_line_old`);
//! - screen: every screen question's target is shown in v2's screen list (`screens_returned`): first (always shown,
//!   marked weak under the floor, 8 Dec day re-run) or at or above the screen floor; at least one screen question;
//! - straddle: every question straddling `T_cut` finds its target in v2's top 10; at least one such question;
//! - a `T_cut` is set, and at least one spoken question.
//! Sound and known-line questions are reported in `details` only.
//!
//! v2 side: `super::search::search` (lane "search") was not in this copy when this was written, so `verify` scores v2
//! with a private minimal scorer (`v2_top`: raw cosine over `embed_vectors`; worded = `line_text`, `command_text` and
//! audio chunks with lines; sound = audio chunks without lines; screen = `screen_span`). `verify_with` takes any scorer:
//! the lane owner can pass one over the real search instead.
//!
//! Question file (`convert_lab_questions` writes it from the lab's `testset.jsonl`):
//! `{"questions":[{"id":"s000","q":"..","kind":"spoken|long_line|screen|sound|straddle|known_line",
//!   "targets":[{"session":98,"utterance":"session-…:19","start_wall_ns":..,"end_wall_ns":..}],"vector":[..]?}]}`
//! A question without `vector` is embedded with `embed_query` (today's model, through the app's provider).
use super::{params::Params, queue::Writer, state};
use anyhow::{Context, Result};
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

#[derive(Default, Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VerifyResult {
    pub pass: bool,
    pub t_cut_wall_ns: u64,
    pub questions: u64,
    pub old_top10: u64,
    pub v2_top10: u64,
    pub long_line_old: u64,
    pub long_line_v2: u64,
    pub screen_pass: bool,
    pub straddle_pass: bool,
    pub details: serde_json::Value,
    pub written_wall_ns: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuestionFile {
    pub questions: Vec<Question>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Question {
    #[serde(default)]
    pub id: String,
    pub q: String,
    #[serde(default = "spoken")]
    pub kind: String,
    #[serde(default)]
    pub targets: Vec<Target>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector: Option<Vec<f32>>,
}
fn spoken() -> String { "spoken".into() }
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Target {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utterance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_wall_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_wall_ns: Option<u64>,
}

/// One scored hit of either scheme.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Scored {
    pub id: String,
    pub kind: String,
    pub session: i64,
    /// The utterance a line hit belongs to (old `…:utterance:<id>` chunks, v2 `line_text` anchors).
    pub utterance: Option<String>,
    pub start_wall_ns: u64,
    pub end_wall_ns: u64,
    pub similarity: f32,
    /// v2 audio chunks: (session, utterance) of each line linked to the chunk.
    #[serde(skip)]
    pub lines: Vec<(i64, String)>,
}

/// Opens the backup index read-only and immutable (`file:<path>?mode=ro&immutable=1`): never writable, no locks, no
/// WAL or shm files touched.
pub fn open_backup(path: &Path) -> Result<Connection> {
    let abs = if path.is_absolute() { path.to_owned() } else { std::env::current_dir()?.join(path) };
    anyhow::ensure!(abs.is_file(), "no backup index at {}", abs.display());
    let mut uri = String::from("file:");
    for b in abs.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => uri.push(b as char),
            _ => uri.push_str(&format!("%{b:02X}")),
        }
    }
    uri.push_str("?mode=ro&immutable=1");
    let db = Connection::open_with_flags(&uri, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.execute_batch("PRAGMA query_only=ON")?;
    Ok(db)
}

fn utterance_of(chunk_id: &str) -> Option<String> {
    let parts: Vec<&str> = chunk_id.splitn(4, ':').collect();
    (parts.len() == 4 && parts[2] == "utterance").then(|| parts[3].to_owned())
}
fn decode(dimensions: i64, data: &[u8]) -> Option<Vec<f32>> {
    let bytes = zstd::bulk::decompress(data, dimensions.max(0) as usize * 4).ok()?;
    crate::audio::pcm_from_bytes(&bytes).ok()
}
fn push_top(top: &mut Vec<Scored>, hit: Scored, k: usize) {
    if top.len() >= k && top.last().is_some_and(|w| w.similarity >= hit.similarity) {
        return;
    }
    let at = top.partition_point(|h| h.similarity >= hit.similarity);
    top.insert(at, hit);
    top.truncate(k);
}

/// Old kinds searched for a question kind (today's search has no kind filter for spoken questions).
fn old_kinds(kind: &str) -> &'static [&'static str] {
    match kind {
        "screen" => &["screen"],
        "sound" => &["other_audio"],
        _ => &["text", "speech_audio", "other_audio", "moment", "screen"],
    }
}
/// The top `k` old hits per question, exact cosine, one pass over the backup's current embeddings.
fn old_top(backup: &Connection, model: &crate::timeline::Model, qs: &[(&Question, Vec<f32>)], k: usize) -> Result<Vec<Vec<Scored>>> {
    let mut tops: Vec<Vec<Scored>> = vec![vec![]; qs.len()];
    let mut stmt = backup.prepare(
        "SELECT c.id,c.kind,c.session,c.start_wall_ns,c.end_wall_ns,v.dimensions,v.data FROM main.chunk_embeddings e JOIN main.timeline_chunks c ON c.id=e.chunk_id AND c.content_hash=e.content_hash JOIN main.vectors v ON v.id=e.vector_id WHERE e.model_id=?1 AND e.model_version=?2 AND e.dimensions=?3",
    )?;
    let mut rows = stmt.query(params![model.id, model.version, model.dimensions as i64])?;
    while let Some(r) = rows.next()? {
        let (id, kind, session, s, e, d, data): (String, String, i64, i64, i64, i64, Vec<u8>) =
            (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?);
        let Some(values) = decode(d, &data) else { continue };
        for (i, (q, qv)) in qs.iter().enumerate() {
            if !old_kinds(&q.kind).contains(&kind.as_str()) {
                continue;
            }
            let sim = super::cosine(qv, &values);
            if tops[i].len() >= k && tops[i].last().is_some_and(|w| w.similarity >= sim) {
                continue;
            }
            let hit = Scored { utterance: utterance_of(&id), id: id.clone(), kind: kind.clone(), session, start_wall_ns: s as u64, end_wall_ns: e as u64, similarity: sim, lines: vec![] };
            push_top(&mut tops[i], hit, k);
        }
    }
    Ok(tops)
}

/// The v2 list a question kind reads: "worded", "screen" or "sound".
fn v2_list(kind: &str) -> &'static str {
    match kind {
        "screen" => "screen",
        "sound" => "sound",
        _ => "worded",
    }
}
/// The private minimal v2 scorer: raw cosine over every `embed_vectors` row of today's model version, read in slices
/// of 512 items; the top `k` of each question's list. Open items end at `now`.
pub fn v2_top(db: &Connection, qs: &[(&Question, Vec<f32>)], k: usize, now: u64) -> Result<Vec<Vec<Scored>>> {
    let version = crate::embedding::MODEL_VERSION;
    let mut tops: Vec<Vec<Scored>> = vec![vec![]; qs.len()];
    let mut after = String::new();
    loop {
        type Row = (String, String, i64, i64, Option<i64>, Option<String>, i64, Vec<u8>, bool);
        let rows: Vec<Row> = db
            .prepare_cached(
                "SELECT i.id,i.kind,i.session,i.start_wall_ns,i.end_wall_ns,i.anchor,v.dimensions,v.data,EXISTS(SELECT 1 FROM main.embed_item_lines l WHERE l.item_id=i.id) FROM main.embed_items i JOIN main.embed_vectors e ON e.item_id=i.id AND e.model_version=?2 JOIN main.vectors v ON v.id=e.vector_id WHERE i.id>?1 ORDER BY i.id LIMIT 512",
            )?
            .query_map(params![after, version], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let n = rows.len();
        for (id, kind, session, s, e, anchor, d, data, worded) in rows {
            after = id.clone();
            let list = match (kind.as_str(), worded) {
                ("screen_span", _) => "screen",
                ("audio_chunk", false) => "sound",
                _ => "worded",
            };
            let Some(values) = decode(d, &data) else { continue };
            let utterance = (kind == "line_text")
                .then(|| anchor.as_deref().and_then(|a| serde_json::from_str::<Value>(a).ok()).and_then(|a| a["utterance"].as_str().map(str::to_owned)))
                .flatten();
            for (i, (q, qv)) in qs.iter().enumerate() {
                if v2_list(&q.kind) != list {
                    continue;
                }
                let sim = super::cosine(qv, &values);
                if tops[i].len() >= k && tops[i].last().is_some_and(|w| w.similarity >= sim) {
                    continue;
                }
                let hit = Scored {
                    id: id.clone(),
                    kind: kind.clone(),
                    session,
                    utterance: utterance.clone(),
                    start_wall_ns: s as u64,
                    end_wall_ns: e.map(|e| e as u64).unwrap_or(now),
                    similarity: sim,
                    lines: vec![],
                };
                push_top(&mut tops[i], hit, k);
            }
        }
        if n < 512 {
            break;
        }
    }
    // Audio chunks name their lines (for utterance matches).
    for top in &mut tops {
        for hit in top.iter_mut().filter(|h| h.kind == "audio_chunk") {
            let anchors: Vec<(i64, Option<String>)> = db
                .prepare_cached("SELECT i.session,i.anchor FROM main.embed_item_lines l JOIN main.embed_items i ON i.id=l.line_id WHERE l.item_id=?1")?
                .query_map([&hit.id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            hit.lines = anchors
                .into_iter()
                .filter_map(|(s, a)| a.and_then(|a| serde_json::from_str::<Value>(&a).ok()).and_then(|a| a["utterance"].as_str().map(|u| (s, u.to_owned()))))
                .collect();
        }
    }
    Ok(tops)
}

/// Whether `hit` answers `q`. `piece`: the long-line rule on v2 (same utterance and overlapping the answer's range);
/// `line_only`: the long-line rule on the old index (same utterance).
fn matches(hit: &Scored, q: &Question, piece: bool, line_only: bool) -> bool {
    q.targets.iter().any(|t| {
        let same_line = t.utterance.as_deref().is_some_and(|u| {
            let session_ok = |s: i64| t.session.is_none_or(|ts| ts == s);
            (hit.utterance.as_deref() == Some(u) && session_ok(hit.session)) || hit.lines.iter().any(|(s, lu)| lu == u && session_ok(*s))
        });
        let overlap = match (t.start_wall_ns, t.end_wall_ns) {
            (Some(s), Some(e)) => hit.start_wall_ns <= e && hit.end_wall_ns >= s,
            (Some(s), None) => hit.end_wall_ns >= s && hit.start_wall_ns <= s,
            _ => false,
        };
        let ranged = t.start_wall_ns.is_some();
        if piece {
            same_line && (!ranged || overlap)
        } else if line_only {
            same_line
        } else {
            same_line || overlap
        }
    })
}
/// Whether a screen or sound target at rank `n` is shown by search: the best entry always is (marked weak under the
/// floor, `search::pick`), any other only at or above the floor.
fn shown(n: Option<usize>, top: &[Scored], floor: f32) -> bool {
    n.is_some_and(|k| k == 1 || top[k - 1].similarity >= floor)
}
/// 1-based rank of the first matching hit in `top` (None: not found).
fn rank(top: &[Scored], q: &Question, piece: bool, line_only: bool) -> Option<usize> {
    top.iter().position(|h| matches(h, q, piece, line_only)).map(|i| i + 1)
}

/// A v2 scorer: the top `k` hits of each question's list.
pub type V2Scorer<'a> = dyn FnMut(&Connection, &[(&Question, Vec<f32>)], usize, u64) -> Result<Vec<Vec<Scored>>> + 'a;

/// B3 with today's parameters and the private v2 scorer (see the module doc). Writes
/// `<root>/embedding-v2/verify-<wall_ns>.json` and `verify-latest.json` and sets `state::VERIFIED` through `writer`.
pub fn verify(root: &Path, db: &Connection, writer: &dyn Writer, backup_index: &Path, questions: &Path, embed_query: &mut dyn FnMut(&str) -> Result<Vec<f32>>) -> Result<VerifyResult> {
    verify_with(root, db, writer, backup_index, questions, embed_query, &super::params::current(), &mut v2_top)
}

/// `verify` with explicit parameters (floors, list sizes) and v2 scorer.
pub fn verify_with(
    root: &Path,
    db: &Connection,
    writer: &dyn Writer,
    backup_index: &Path,
    questions: &Path,
    embed_query: &mut dyn FnMut(&str) -> Result<Vec<f32>>,
    params: &Params,
    v2: &mut V2Scorer<'_>,
) -> Result<VerifyResult> {
    let file: QuestionFile = serde_json::from_slice(&std::fs::read(questions).with_context(|| format!("reading {}", questions.display()))?)
        .with_context(|| format!("parsing {}", questions.display()))?;
    let backup = open_backup(backup_index)?;
    let model = crate::embedding::model();
    let mut qs: Vec<(&Question, Vec<f32>)> = vec![];
    for q in &file.questions {
        let mut v = match &q.vector {
            Some(v) => v.clone(),
            None => embed_query(&q.q).with_context(|| format!("embedding question {}", q.id))?,
        };
        anyhow::ensure!(v.len() == model.dimensions, "question {} has {} dimensions, the model {}", q.id, v.len(), model.dimensions);
        super::normalize(&mut v);
        qs.push((q, v));
    }
    let now = crate::wall_ns();
    let old = old_top(&backup, &model, &qs, 10)?;
    let new = v2(db, &qs, 10, now)?;
    let t_cut = state::t_cut(db)?;
    let mut r = VerifyResult { t_cut_wall_ns: t_cut.unwrap_or(0), questions: qs.len() as u64, ..Default::default() };
    let (mut spoken, mut screens, mut screens_ok, mut straddles, mut straddles_ok) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut long_lines = 0u64;
    let (mut sound_old, mut sound_v2, mut known_old, mut known_v2) = (0u64, 0u64, 0u64, 0u64);
    let mut per = vec![];
    for (i, (q, _)) in qs.iter().enumerate() {
        let long = q.kind == "long_line";
        let o = rank(&old[i], q, false, long);
        let n = if q.kind == "screen" {
            rank(&new[i][..new[i].len().min(params.screens_returned)], q, false, false)
        } else if q.kind == "sound" {
            rank(&new[i][..new[i].len().min(params.sounds_returned)], q, false, false)
        } else {
            rank(&new[i], q, long, false)
        };
        let best = new[i].first().map(|h| h.similarity);
        match q.kind.as_str() {
            "long_line" => {
                long_lines += 1;
                r.long_line_old += u64::from(o.is_some());
                r.long_line_v2 += u64::from(n.is_some());
            }
            "screen" => {
                screens += 1;
                screens_ok += u64::from(shown(n, &new[i], params.screen_floor));
            }
            "straddle" => {
                straddles += 1;
                straddles_ok += u64::from(n.is_some());
            }
            "sound" => {
                sound_old += u64::from(o.is_some());
                sound_v2 += u64::from(shown(n, &new[i], params.sound_floor));
            }
            "known_line" => {
                known_old += u64::from(o.is_some());
                known_v2 += u64::from(n.is_some());
            }
            _ => {
                spoken += 1;
                r.old_top10 += u64::from(o.is_some());
                r.v2_top10 += u64::from(n.is_some());
            }
        }
        per.push(json!({"id": q.id, "kind": q.kind, "old_rank": o, "v2_rank": n, "old_best": old[i].first().map(|h| h.similarity), "v2_best": best}));
    }
    r.screen_pass = screens > 0 && screens_ok == screens;
    r.straddle_pass = straddles > 0 && straddles_ok == straddles;
    let spoken_ok = spoken > 0 && r.v2_top10 + 3 >= r.old_top10;
    // B3 needs the 20 long-line questions: none asked is no pass (review finding 7, 8 Dec).
    let long_ok = long_lines > 0 && r.long_line_v2 + 3 >= r.long_line_old;
    r.pass = t_cut.is_some() && spoken_ok && long_ok && r.screen_pass && r.straddle_pass;
    r.details = json!({
        "scorer": "private minimal v2 scorer: raw cosine over embed_vectors (worded, screen, sound lists); not the reranked search",
        "backup": backup_index.display().to_string(),
        "t_cut_set": t_cut.is_some(),
        "spoken": spoken, "spoken_ok": spoken_ok, "long_line_ok": long_ok,
        "screen_questions": screens, "screen_ok": screens_ok, "screen_floor": params.screen_floor,
        "straddle_questions": straddles, "straddle_ok": straddles_ok,
        "sound_old": sound_old, "sound_v2": sound_v2, "sound_floor": params.sound_floor,
        "known_line_old": known_old, "known_line_v2": known_v2,
        "per_question": per,
    });
    r.written_wall_ns = crate::wall_ns();
    let dir = super::files_dir(root);
    crate::private_dir(&dir)?;
    let bytes = serde_json::to_vec_pretty(&r)?;
    crate::atomic_write(&dir.join(format!("verify-{}.json", r.written_wall_ns)), &bytes)?;
    crate::atomic_write(&dir.join("verify-latest.json"), &bytes)?;
    let marker = serde_json::to_string(&json!({"pass": r.pass, "t_cut_wall_ns": r.t_cut_wall_ns, "written_wall_ns": r.written_wall_ns, "old_top10": r.old_top10, "v2_top10": r.v2_top10}))?;
    writer.write(Box::new(move |db| state::set(db, state::VERIFIED, &marker)))?;
    state::write_status(root, "verify", json!({"pass": r.pass, "t_cut_wall_ns": r.t_cut_wall_ns, "old_top10": r.old_top10, "v2_top10": r.v2_top10, "long_line_old": r.long_line_old, "long_line_v2": r.long_line_v2, "screen_pass": r.screen_pass, "straddle_pass": r.straddle_pass}))?;
    Ok(r)
}

/// Converts a lab question set into the verify format and merges it into `out` (questions already there by id stay).
/// Reads JSON lines in the reranker lab's `testset.jsonl` shape (`qid`, `question`, `id` = the old text chunk
/// `<session>:text:utterance:<utterance id>`, `start`, `end` wall ns) or lines already in this format (`q`,
/// `targets`); every converted question gets `kind`. Returns the number of questions in `out` afterwards.
///
/// Recipe for B3: `convert_lab_questions(lab/reranker-2026-11-13/data/testset.jsonl, "spoken", out)` for the 60;
/// the night check's long-line questions with kind `long_line` (targets: the utterance and the answer's wall range);
/// its screen and sound questions with `screen` / `sound` (targets: wall ranges); then one hand-written `straddle`
/// question whose target range crosses `T_cut`.
pub fn convert_lab_questions(input: &Path, kind: &str, out: &Path) -> Result<usize> {
    let mut file: QuestionFile = match std::fs::read(out) {
        Ok(b) => serde_json::from_slice(&b).with_context(|| format!("parsing {}", out.display()))?,
        Err(_) => QuestionFile::default(),
    };
    let known: std::collections::HashSet<String> = file.questions.iter().map(|q| q.id.clone()).collect();
    let text = std::fs::read_to_string(input).with_context(|| format!("reading {}", input.display()))?;
    for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(line).with_context(|| format!("{} line {}", input.display(), n + 1))?;
        let mut q = if v.get("q").is_some() {
            serde_json::from_value::<Question>(v.clone())?
        } else {
            let id = v["id"].as_str().unwrap_or_default();
            let session = id.split(':').next().and_then(|s| s.parse::<i64>().ok());
            Question {
                id: v["qid"].as_str().map(str::to_owned).unwrap_or_else(|| format!("q{n}")),
                q: v["question"].as_str().context("question text")?.to_owned(),
                kind: kind.to_owned(),
                targets: vec![Target { session, utterance: utterance_of(id), start_wall_ns: v["start"].as_u64(), end_wall_ns: v["end"].as_u64() }],
                vector: None,
            }
        };
        if q.id.is_empty() {
            q.id = format!("{kind}{n}");
        }
        q.kind = kind.to_owned();
        if !known.contains(&q.id) {
            file.questions.push(q);
        }
    }
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::atomic_write(out, &serde_json::to_vec_pretty(&file)?)?;
    Ok(file.questions.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_target_counts_when_search_shows_it() {
        let hit = |s: f32| Scored { similarity: s, ..Default::default() };
        let top = vec![hit(0.74), hit(0.73)];
        // First under the floor: search shows it marked weak (the dark-chapel case, 0.740 under 0.7656).
        assert!(shown(Some(1), &top, 0.7656));
        // Second under the floor: search cuts the list there.
        assert!(!shown(Some(2), &top, 0.7656));
        assert!(shown(Some(2), &[hit(0.8), hit(0.77)], 0.7656));
        assert!(!shown(None, &top, 0.0));
    }
}
