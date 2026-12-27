//! Embedding scheme v2: embed each thing once (lab/embedding-map-1207/SPEC.md, final revision 3, approved by Toby).
//!
//! Four item kinds (`screen_span`, `audio_chunk`, `line_text`, `command_text`) in their own tables beside the archive.
//! Every v2 row is derived from archive tables, so dropping the v2 tables loses no archive data; nothing here ever
//! deletes or rewrites archive rows. The only vector deletions are the SPEC's approved ones (`cleanup`), each guarded
//! inside its own delete statement.
//!
//! Dark by default: with no `T_cut` recorded (`state::t_cut`), nothing in the app calls into v2 and today's path runs
//! unchanged. Read docs/embedding-v2.md for the conductor's keys and the night order.
pub mod backfill;
pub mod cleanup;
pub mod control;
pub mod cut;
pub mod forget;
pub mod params;
pub mod presence;
pub mod project;
pub mod queue;
pub mod search;
pub mod source;
pub mod state;
pub mod verify;

pub use params::Params;

use anyhow::{bail, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

/// The v2 tables (SPEC §3). Additive: created empty at index open, never touching an existing table.
/// `embed_v2_state` is a small register (T_cut, the search switch, the verified-pass marker), updated in place.
/// `embed_evidence_named` holds the evidence-named vector set (A4) between its build and the cleanup.
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS embed_items(id TEXT PRIMARY KEY, kind TEXT NOT NULL CHECK(kind IN ('screen_span','audio_chunk','line_text','command_text')), session INTEGER NOT NULL, source TEXT NOT NULL, start_ns INTEGER NOT NULL, end_ns INTEGER, start_wall_ns INTEGER NOT NULL, end_wall_ns INTEGER, anchor TEXT, title TEXT, presence_rule TEXT, words_missing INTEGER NOT NULL DEFAULT 0, state TEXT NOT NULL CHECK(state IN ('open','cut','ready','closed')), embed_key TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS embed_vectors(item_id TEXT NOT NULL, model_id TEXT NOT NULL, model_version TEXT NOT NULL, dimensions INTEGER NOT NULL, runtime TEXT NOT NULL, embed_key TEXT NOT NULL, vector_id TEXT NOT NULL, origin_item TEXT NOT NULL, input_start_ns INTEGER, input_end_ns INTEGER, shared_with_old INTEGER NOT NULL DEFAULT 0, created_wall_ns INTEGER NOT NULL, PRIMARY KEY(item_id, model_version)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS embed_queue(item_id TEXT PRIMARY KEY, ready_wall_ns INTEGER NOT NULL, reason TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, error TEXT, retired INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS embed_item_lines(item_id TEXT NOT NULL, line_id TEXT NOT NULL, PRIMARY KEY(item_id, line_id)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS embed_watermark(source TEXT PRIMARY KEY, session INTEGER NOT NULL, host_ns INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS embed_changes(seq INTEGER PRIMARY KEY, item_id TEXT NOT NULL, op TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS embed_v2_state(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS embed_evidence_named(id TEXT PRIMARY KEY) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS embed_queue_due ON embed_queue(ready_wall_ns) WHERE retired=0;
CREATE INDEX IF NOT EXISTS embed_queue_live ON embed_queue(ready_wall_ns) WHERE retired=0 AND reason<>'backfill';
CREATE INDEX IF NOT EXISTS embed_items_open ON embed_items(kind, source) WHERE state='open';
CREATE INDEX IF NOT EXISTS embed_items_time ON embed_items(kind, end_wall_ns, start_wall_ns);
CREATE INDEX IF NOT EXISTS embed_items_key ON embed_items(embed_key);
CREATE INDEX IF NOT EXISTS embed_vectors_vec ON embed_vectors(vector_id);
CREATE INDEX IF NOT EXISTS embed_vectors_origin ON embed_vectors(origin_item);
CREATE INDEX IF NOT EXISTS embed_item_lines_line ON embed_item_lines(line_id);
";

/// The v2 item kinds (SPEC §1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    ScreenSpan,
    AudioChunk,
    LineText,
    CommandText,
}
impl Kind {
    pub const ALL: [Kind; 4] = [Kind::ScreenSpan, Kind::AudioChunk, Kind::LineText, Kind::CommandText];
    pub fn name(self) -> &'static str {
        match self {
            Kind::ScreenSpan => "screen_span",
            Kind::AudioChunk => "audio_chunk",
            Kind::LineText => "line_text",
            Kind::CommandText => "command_text",
        }
    }
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "screen_span" => Kind::ScreenSpan,
            "audio_chunk" => Kind::AudioChunk,
            "line_text" => Kind::LineText,
            "command_text" => Kind::CommandText,
            other => bail!("unknown v2 kind {other}"),
        })
    }
    /// Id prefix (ids sort by time within a kind and session).
    fn prefix(self) -> &'static str {
        match self {
            Kind::ScreenSpan => "span",
            Kind::AudioChunk => "chunk",
            Kind::LineText => "line",
            Kind::CommandText => "command",
        }
    }
}

/// `kind:session:zero-padded host ns:…` (SPEC §1 "Identity and keys"). Ids sort by time within kind and session;
/// a replay produces the same id, so `INSERT OR IGNORE` makes it a no-op.
pub fn item_id(kind: Kind, session: i64, host_ns: u64, rest: &str) -> String {
    format!("{}:{session}:{host_ns:020}:{rest}", kind.prefix())
}
/// Span id: display + anchor ns.
pub fn span_id(session: i64, display: &str, anchor_ns: u64) -> String { item_id(Kind::ScreenSpan, session, anchor_ns, display) }
/// Chunk id: stable source + start ns.
pub fn chunk_id(session: i64, source: &str, start_ns: u64) -> String { item_id(Kind::AudioChunk, session, start_ns, source) }
/// Line id: utterance id + first word index. `host_ns` is the first word's time (for sorting only).
pub fn line_id(session: i64, utterance: &str, first_word: usize, host_ns: u64) -> String {
    item_id(Kind::LineText, session, host_ns, &format!("{utterance}#{first_word}"))
}
/// Command id: decision id.
pub fn command_id(session: i64, decision: &str, host_ns: u64) -> String { item_id(Kind::CommandText, session, host_ns, decision) }

/// `embed_key`s: identity, written once, never recomputed. No encoded bytes, end times, tags, speakers or titles.
pub fn span_key(session: i64, display: &str, segment: i64, anchor_ns: u64) -> String {
    format!("span:{session}:{display}:{segment}:{anchor_ns}")
}
pub fn chunk_key(session: i64, source: &str, start_ns: u64, end_ns: u64) -> String {
    format!("chunk:{session}:{source}:{start_ns}:{end_ns}")
}
pub fn line_key(utterance: &str, first_word: usize, words: &str) -> String {
    format!("line:{utterance}:{first_word}:{}", &crate::hash(words.as_bytes())[..16])
}
pub fn command_key(decision: &str, text: &str) -> String {
    format!("command:{decision}:{}", &crate::hash(text.as_bytes())[..16])
}

/// One v2 item row as written (SPEC §3 `embed_items`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub kind: Kind,
    pub session: i64,
    pub source: String,
    pub start_ns: u64,
    /// None while open: the recorder holds the end; range search treats it as "now".
    pub end_ns: Option<u64>,
    pub start_wall_ns: u64,
    pub end_wall_ns: Option<u64>,
    /// Screen span: `{"segment":..,"host_ns":..}` of the anchor frame; lines/chunks: the utterance or line id.
    pub anchor: Option<String>,
    pub title: Option<String>,
    pub presence_rule: Option<String>,
    pub words_missing: bool,
    pub state: String,
    pub embed_key: String,
}
impl Item {
    /// Insert once (a replay is a no-op). Returns whether a row was written.
    pub fn insert(&self, db: &Connection) -> Result<bool> {
        Ok(db.execute(
            "INSERT OR IGNORE INTO main.embed_items(id,kind,session,source,start_ns,end_ns,start_wall_ns,end_wall_ns,anchor,title,presence_rule,words_missing,state,embed_key) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
            params![self.id, self.kind.name(), self.session, self.source, self.start_ns as i64, self.end_ns.map(|n| n as i64),
                self.start_wall_ns as i64, self.end_wall_ns.map(|n| n as i64), self.anchor, self.title, self.presence_rule,
                self.words_missing as i64, self.state, self.embed_key],
        )? > 0)
    }
    pub fn load(db: &Connection, id: &str) -> Result<Option<Item>> {
        Ok(db
            .query_row(
                "SELECT id,kind,session,source,start_ns,end_ns,start_wall_ns,end_wall_ns,anchor,title,presence_rule,words_missing,state,embed_key FROM main.embed_items WHERE id=?1",
                [id],
                Item::from_row,
            )
            .optional()?)
    }
    pub fn from_row(r: &rusqlite::Row) -> rusqlite::Result<Item> {
        let kind: String = r.get(1)?;
        Ok(Item {
            id: r.get(0)?,
            kind: Kind::parse(&kind).map_err(|e| rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, e.into()))?,
            session: r.get(2)?,
            source: r.get(3)?,
            start_ns: r.get::<_, i64>(4)? as u64,
            end_ns: r.get::<_, Option<i64>>(5)?.map(|n| n as u64),
            start_wall_ns: r.get::<_, i64>(6)? as u64,
            end_wall_ns: r.get::<_, Option<i64>>(7)?.map(|n| n as u64),
            anchor: r.get(8)?,
            title: r.get(9)?,
            presence_rule: r.get(10)?,
            words_missing: r.get::<_, i64>(11)? != 0,
            state: r.get(12)?,
            embed_key: r.get(13)?,
        })
    }
    /// Close an open item: its end is written once (SPEC §1 "Open spans"). Extending a span or chunk never touches
    /// its vector (`vectors_replaced` stays zero).
    pub fn close(db: &Connection, id: &str, end_ns: u64, end_wall_ns: u64) -> Result<bool> {
        Ok(db.execute(
            "UPDATE main.embed_items SET end_ns=?2,end_wall_ns=?3,state=CASE WHEN state='open' THEN 'closed' ELSE state END WHERE id=?1 AND (end_ns IS NULL OR state='open')",
            params![id, end_ns as i64, end_wall_ns as i64],
        )? > 0)
    }
}

/// One media part of a v2 model input, in memory (SPEC §0: no temporary files). The embedder adapter decides how it
/// reaches the worker; the lane "media" adapter sends these over its framed protocol.
#[derive(Clone, Debug, PartialEq)]
pub enum Media {
    Text(String),
    /// RGB8, already resized to the model's input (the bit-exact port of the worker's bicubic).
    Image { rgb: std::sync::Arc<Vec<u8>>, width: u32, height: u32 },
    /// Mono float PCM.
    Audio { samples: std::sync::Arc<Vec<f32>>, rate: u32 },
}
/// One model input: its parts in order (an audio chunk is the words timed inside it, then its audio: the order today's
/// stored vectors and the night check's parity inputs were made with).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Input {
    pub parts: Vec<Media>,
}
impl Input {
    pub fn text(text: &str) -> Self { Input { parts: vec![Media::Text(text.to_owned())] } }
}

/// The narrow model interface v2 uses: one call embeds up to `params::BATCH` same-kind inputs, one result per input.
/// The merge with lane "media" is a small adapter implementing this over its `embed_batch` API.
pub trait Embedder {
    /// Model identity: `MODEL_ID`, `MODEL_VERSION` (byte-identical to today's), dimensions.
    fn model(&self) -> crate::timeline::Model { crate::embedding::model() }
    /// The real runtime (MLX version, batch size, media path), stored in `embed_vectors.runtime`.
    fn runtime(&self) -> String;
    /// True when media reaches the worker in memory (no temporary files). Backfill and the `T_cut` flip refuse on the
    /// file path (SPEC §0, Dependencies).
    fn in_memory_media(&self) -> bool;
    /// The queue checks AC before every backfill batch. Test embedders need no power source.
    /// Native adapters isolate live and historical rows. Generic embedders retain mixed queue semantics.
    fn workload(&self) -> Option<crate::embedding_power::Workload> { None }
    fn bulk_allowed(&self) -> bool { true }
    fn batch_limit(&mut self, _kind: Kind) -> usize { params::BATCH }
    /// Enter or leave bulk mode (backfills, full re-indexes): enables GPU fast mode while true, returns to live ANE
    /// when false.
    fn set_bulk(&mut self, _bulk: bool) {}
    fn embed_batch(&mut self, kind: Kind, inputs: &[Input], more: &mut dyn FnMut() -> bool) -> Vec<Result<Vec<f32>>>;
}

/// A deterministic, inference-free embedder for tests: a unit vector from the hash of each input's parts. Inputs
/// with equal parts give equal vectors. `fail` lists texts that fail (item-specific failures).
#[derive(Default)]
pub struct FakeEmbedder {
    pub calls: usize,
    pub items: usize,
    pub fail: Vec<String>,
    /// When set, every call fails as a worker outage (never an attempt).
    pub down: bool,
    /// Pinned vectors by text: lets a test place inputs at a chosen cosine.
    pub pinned: std::collections::HashMap<String, Vec<f32>>,
    pub file_media: bool,
}
impl FakeEmbedder {
    pub fn vector_for(input: &Input) -> Vec<f32> {
        let mut seed = Vec::new();
        for p in &input.parts {
            match p {
                Media::Text(t) => seed.extend_from_slice(t.as_bytes()),
                Media::Image { rgb, width, height } => {
                    seed.extend_from_slice(&width.to_le_bytes());
                    seed.extend_from_slice(&height.to_le_bytes());
                    seed.extend_from_slice(crate::hash(rgb).as_bytes());
                }
                Media::Audio { samples, rate } => {
                    seed.extend_from_slice(&rate.to_le_bytes());
                    seed.extend_from_slice(crate::hash(&crate::audio::pcm_bytes(samples)).as_bytes());
                }
            }
        }
        unit_from_seed(&seed)
    }
}
/// A unit 768-vector derived from `seed` (tests and fakes).
pub fn unit_from_seed(seed: &[u8]) -> Vec<f32> {
    let mut out = Vec::with_capacity(crate::embedding::DIMENSIONS);
    let mut block = 0u32;
    while out.len() < crate::embedding::DIMENSIONS {
        let mut b = seed.to_vec();
        b.extend_from_slice(&block.to_le_bytes());
        let h = <sha2::Sha256 as sha2::Digest>::digest(&b);
        for c in h.chunks(2) {
            if out.len() < crate::embedding::DIMENSIONS {
                out.push((u16::from_le_bytes([c[0], c[1]]) as f32 / 65535.0) - 0.5);
            }
        }
        block += 1;
    }
    normalize(&mut out);
    out
}
pub fn normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| (*x as f64) * (*x as f64)).sum::<f64>().sqrt() as f32;
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
}
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let (mut d, mut na, mut nb) = (0f64, 0f64, 0f64);
    for (x, y) in a.iter().zip(b) {
        d += *x as f64 * *y as f64;
        na += *x as f64 * *x as f64;
        nb += *y as f64 * *y as f64;
    }
    if na == 0.0 || nb == 0.0 { 0.0 } else { (d / (na.sqrt() * nb.sqrt())) as f32 }
}
impl Embedder for FakeEmbedder {
    fn runtime(&self) -> String { "fake".into() }
    fn in_memory_media(&self) -> bool { !self.file_media }
    fn embed_batch(&mut self, _kind: Kind, inputs: &[Input], _more: &mut dyn FnMut() -> bool) -> Vec<Result<Vec<f32>>> {
        self.calls += 1;
        inputs
            .iter()
            .map(|i| {
                if self.down {
                    return Err(anyhow::Error::new(queue::Outage("worker down".into())));
                }
                let text = i.parts.iter().find_map(|p| if let Media::Text(t) = p { Some(t.as_str()) } else { None });
                if let Some(t) = text {
                    if self.fail.iter().any(|f| f == t) {
                        anyhow::bail!("EmbeddingGemma 2: fake item failure for {t}");
                    }
                    if let Some(v) = self.pinned.get(t) {
                        self.items += 1;
                        return Ok(v.clone());
                    }
                }
                self.items += 1;
                Ok(FakeEmbedder::vector_for(i))
            })
            .collect()
    }
}

/// Probes a recorded frame for the screen detector's dHash (64-bit, 9×8 grey) when the detector mode needs it
/// (`params::Detector::And`/`Or`). Implemented over the archive's frame decoder (`source.rs`); tests use fakes.
pub trait FrameProbe {
    fn dhash(&mut self, session: i64, segment: i64, host_ns: u64) -> Result<Option<u64>>;
}

/// Decode a stored vector (zstd float32, `vectors.data`).
pub fn vector_values(db: &Connection, id: &str) -> Result<Vec<f32>> { crate::records::vector_values(db, id) }

/// Where v2 writes its machine-readable files (status, verify result): `<archive root>/embedding-v2/`.
pub fn files_dir(root: &std::path::Path) -> std::path::PathBuf { root.join("embedding-v2") }
