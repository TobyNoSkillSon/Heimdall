//! The gaze track of Seeing's camera: where on the screen the user looked, sample by sample, kept in full for good (17 Nov:
//! "We want to keep the full data"). Each sample carries the screen point (when calibrated), the circle that holds his
//! gaze about 9 times in 10, a confidence, and the measurements under the point (head rotation and position, both eyes'
//! pupil offsets, eye openness, the gaze model's raw output, the eye landmarks), so the mapping to the screen can be
//! redone later without the video. Only the personal edition writes it (`gaze` crate; the public edition has no camera).
//!
//! Clocks as in the input journal (`input.rs`): `host_ns` is the screen recorder's clock (capture's mach host time; the
//! camera's sample times are converted to it), `wall_ns` is Unix time. Join footage by host time, read ranges by wall
//! time.
//!
//! Tables, all removed in range by a `screen` forget (`forget.rs`), and rows of a forgotten range that were still in
//! flight dropped at insert:
//! - `gaze_samples`: one row per computed frame;
//! - `gaze_gaps`: why no sample was written from a time on (Seeing off, camera off, dark, no face, asleep…);
//! - `gaze_anchors`: the clicks the calibration learned from (time, display, point; held out or fitted);
//! - `face_counts`: how many faces the camera saw, written when the count changes (other people in frame);
//! - `gaze_runs`: which estimator and calibration wrote the samples; a recompute over old footage writes a new run that
//!   supersedes the old one, and readers skip superseded runs. Nothing is overwritten.
//!
//! The camera footage itself is in `video_segments`/`video_samples` under the reserved display
//! [`crate::video::CAMERA_DISPLAY`].
//!
//! The guided calibrations (`gaze::guided::Store`, crates/gaze) keep face measurements of their dots in one file,
//! [`CALIBRATION_FILE`]: a `screen` forget removes every calibration taken in its range from it too
//! ([`forget_calibrations`]), and the gaze worker drops them from memory at its next turn (it reads `forgotten_ranges`).
//!
//! Every guided run is also kept whole for training under [`TRAINING_DIR`] (bug note 2026-12-01T10-26-07, written by
//! `gaze::training`): its camera samples at full rate, its dots and its frames' measurements, outside tiering and the
//! calibration's point cap. A `screen` forget removes the runs and looked-at clicks taken in its range
//! ([`forget_training`]), the same rule as the archive.
use crate::store;
use anyhow::{bail, ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub(crate) fn schema() -> &'static str {
    "
CREATE TABLE IF NOT EXISTS gaze_runs(id INTEGER PRIMARY KEY, model TEXT NOT NULL, model_version TEXT NOT NULL, calibration TEXT NOT NULL, started_wall_ns INTEGER NOT NULL, mode TEXT NOT NULL CHECK(mode IN ('live','recompute')), supersedes INTEGER);
CREATE TABLE IF NOT EXISTS gaze_samples(id INTEGER PRIMARY KEY, session INTEGER, run INTEGER NOT NULL, host_ns INTEGER NOT NULL, wall_ns INTEGER NOT NULL, display INTEGER, x REAL, y REAL, radius_pt REAL, confidence REAL NOT NULL, measurement BLOB NOT NULL);
CREATE INDEX IF NOT EXISTS gaze_samples_wall ON gaze_samples(wall_ns);
CREATE TABLE IF NOT EXISTS gaze_gaps(id INTEGER PRIMARY KEY, session INTEGER, host_ns INTEGER NOT NULL, wall_ns INTEGER NOT NULL, reason TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS gaze_gaps_wall ON gaze_gaps(wall_ns);
CREATE TABLE IF NOT EXISTS gaze_anchors(id INTEGER PRIMARY KEY, session INTEGER, host_ns INTEGER NOT NULL, wall_ns INTEGER NOT NULL, display INTEGER, x REAL NOT NULL, y REAL NOT NULL, kind TEXT NOT NULL, held_out INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS gaze_anchors_wall ON gaze_anchors(wall_ns);
CREATE TABLE IF NOT EXISTS face_counts(id INTEGER PRIMARY KEY, session INTEGER, host_ns INTEGER NOT NULL, wall_ns INTEGER NOT NULL, faces INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS face_counts_wall ON face_counts(wall_ns);
"
}

/// The gaze tables a `screen` forget empties in its range, as its report names them.
pub const TABLES: &[&str] = &["gaze_samples", "gaze_gaps", "gaze_anchors", "face_counts"];

/// What one frame measured, before any mapping to the screen. Angles in radians, positions in the camera frame
/// normalised 0..1 (top-left origin), the face origin in centimetres from the camera (x right, y up, z away).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Measurement {
    /// Head yaw, pitch, roll.
    pub head: [f32; 3],
    /// Face box: centre x, centre y, width, height.
    pub face: [f32; 4],
    /// The face's position from the camera, in cm.
    pub origin_cm: [f32; 3],
    /// Each pupil's offset from its eye's centre, in eye widths (x) and eye heights (y): left eye, then right.
    pub pupils: [f32; 4],
    /// Each eye's openness, its height over its width: left, right.
    pub openness: [f32; 2],
    /// The gaze model's own screen point before calibration (BlazeGaze's normalised x, y), when it ran.
    pub model: Option<[f32; 2]>,
    /// The eye landmarks used, normalised in the frame.
    pub landmarks: Vec<[f32; 2]>,
}

/// The layout version of [`Measurement::encode`].
const MEASUREMENT_V1: u8 = 1;
impl Measurement {
    /// A compact little-endian layout (about 220 bytes with 18 landmarks): version byte, 18 f32 values (head, face,
    /// origin, pupils, openness), a flag and the model's two values, a u16 count and the landmarks.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + 18 * 4 + 1 + 8 + 2 + self.landmarks.len() * 8);
        out.push(MEASUREMENT_V1);
        for v in self.head.iter().chain(&self.face).chain(&self.origin_cm).chain(&self.pupils).chain(&self.openness) {
            out.extend_from_slice(&v.to_le_bytes());
        }
        match self.model {
            Some([x, y]) => {
                out.push(1);
                out.extend_from_slice(&x.to_le_bytes());
                out.extend_from_slice(&y.to_le_bytes());
            }
            None => out.push(0),
        }
        let n = self.landmarks.len().min(u16::MAX as usize);
        out.extend_from_slice(&(n as u16).to_le_bytes());
        for [x, y] in &self.landmarks[..n] {
            out.extend_from_slice(&x.to_le_bytes());
            out.extend_from_slice(&y.to_le_bytes());
        }
        out
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        struct Cursor<'a>(&'a [u8]);
        impl<'a> Cursor<'a> {
            fn take(&mut self, n: usize) -> Result<&'a [u8]> {
                ensure!(n <= self.0.len(), "gaze measurement truncated");
                let (head, rest) = self.0.split_at(n);
                self.0 = rest;
                Ok(head)
            }
            fn f32(&mut self) -> Result<f32> {
                Ok(f32::from_le_bytes(self.take(4)?.try_into()?))
            }
        }
        let mut c = Cursor(bytes);
        ensure!(c.take(1)?[0] == MEASUREMENT_V1, "unknown gaze measurement layout");
        let mut m = Measurement::default();
        for v in m.head.iter_mut().chain(m.face.iter_mut()).chain(m.origin_cm.iter_mut()).chain(m.pupils.iter_mut()).chain(m.openness.iter_mut()) {
            *v = c.f32()?;
        }
        if c.take(1)?[0] == 1 {
            m.model = Some([c.f32()?, c.f32()?]);
        }
        let n = u16::from_le_bytes(c.take(2)?.try_into()?) as usize;
        for _ in 0..n {
            m.landmarks.push([c.f32()?, c.f32()?]);
        }
        Ok(m)
    }
}

/// One gaze sample. `display` is the CoreGraphics display the gaze is on; `point` is normalised 0..1 in that display's
/// frame (top-left origin), absent while the calibration cannot place it (uncalibrated, or another display its clicks
/// have not taught yet: then only `display` says where). `radius_pt` is the circle around the point that holds the
/// true gaze about 9 times in 10, in points.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub host_ns: u64,
    pub wall_ns: u64,
    pub display: Option<u32>,
    pub point: Option<[f64; 2]>,
    pub radius_pt: Option<f64>,
    pub confidence: f64,
    pub measurement: Measurement,
}

/// Why no gaze sample is written from a time on. A gap lasts until the next sample or `Resumed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapReason {
    /// Seeing was turned off: the camera stops with it.
    SeeingOff,
    /// The camera's own switch is off.
    CameraOff,
    /// The camera is unavailable (lid closed, or no camera).
    LidClosed,
    /// Another app took the camera.
    CameraInUse,
    /// Too dark to see the eyes.
    Dark,
    /// No face in the frame (he is away).
    NoFace,
    /// Eyes closed or the head turned away from the screen.
    NotAtScreen,
    /// No camera permission.
    Permission,
    /// The Mac's display is asleep or the screen is locked: the camera never records him asleep.
    Asleep,
    /// The disk reached its floor: recording stopped until he decides.
    DiskFloor,
    /// The gaze computation went over its processor budget and paused; footage goes on.
    OverBudget,
    /// The camera runs but Camera ▸ Eye Tracking is off: footage only, no gaze is computed.
    EyeTrackingOff,
    /// The camera came back after a gap.
    Resumed,
}
impl GapReason {
    pub fn name(self) -> &'static str {
        match self {
            GapReason::SeeingOff => "seeing_off",
            GapReason::CameraOff => "camera_off",
            GapReason::LidClosed => "lid_closed",
            GapReason::CameraInUse => "camera_in_use",
            GapReason::Dark => "dark",
            GapReason::NoFace => "no_face",
            GapReason::NotAtScreen => "not_at_screen",
            GapReason::Permission => "permission",
            GapReason::Asleep => "asleep",
            GapReason::DiskFloor => "disk_floor",
            GapReason::OverBudget => "over_budget",
            GapReason::EyeTrackingOff => "eye_tracking_off",
            GapReason::Resumed => "resumed",
        }
    }
    pub fn parse(s: &str) -> Result<Self> {
        Ok(serde_json::from_value(serde_json::Value::String(s.to_owned()))?)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gap {
    pub host_ns: u64,
    pub wall_ns: u64,
    pub reason: GapReason,
}

/// A moment where he looked at a known point: a click (global points, top-left origin of the main display).
/// `held_out` anchors measure the calibration's error instead of fitting it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Anchor {
    pub host_ns: u64,
    pub wall_ns: u64,
    pub display: Option<u32>,
    pub x: f64,
    pub y: f64,
    pub kind: String,
    pub held_out: bool,
}

/// How many faces the camera saw from a time on.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FaceCount {
    pub host_ns: u64,
    pub wall_ns: u64,
    pub faces: u32,
}

/// One write of the gaze recorder.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Sample(Sample),
    Gap(Gap),
    Anchor(Anchor),
    Faces(FaceCount),
}
impl Row {
    fn wall_ns(&self) -> u64 {
        match self {
            Row::Sample(s) => s.wall_ns,
            Row::Gap(g) => g.wall_ns,
            Row::Anchor(a) => a.wall_ns,
            Row::Faces(f) => f.wall_ns,
        }
    }
}

/// Starts a run: which estimator and calibration write its samples. `supersedes`: the run a recompute replaces.
pub fn begin_run(db: &Connection, model: &str, model_version: &str, calibration: &str, recompute: bool, supersedes: Option<i64>) -> Result<i64> {
    ensure!(!model.trim().is_empty(), "a gaze run names its model");
    db.execute(
        "INSERT INTO gaze_runs(model,model_version,calibration,started_wall_ns,mode,supersedes) VALUES(?1,?2,?3,?4,?5,?6)",
        params![model, model_version, calibration, crate::wall_ns() as i64, if recompute { "recompute" } else { "live" }, supersedes],
    )?;
    Ok(db.last_insert_rowid())
}

/// Writes `rows` of `run` in the caller's transaction. A row inside a range a `screen` forget already took is dropped
/// (rows queued while the forget ran: the recorder batches and its writer queues, as the input journal's do).
pub fn insert(db: &Connection, session: Option<i64>, run: i64, rows: &[Row]) -> Result<()> {
    let (Some(lo), Some(hi)) = (rows.iter().map(Row::wall_ns).min(), rows.iter().map(Row::wall_ns).max()) else { return Ok(()) };
    let forgotten = crate::input::forgotten_screen_ranges_between(db, lo, hi)?;
    let kept = rows.iter().filter(|r| !forgotten.iter().any(|(from, to)| (*from..*to).contains(&r.wall_ns())));
    for row in kept {
        match row {
            Row::Sample(s) => {
                if let Some([x, y]) = s.point {
                    ensure!(x.is_finite() && y.is_finite(), "a gaze point is finite");
                }
                db.prepare_cached("INSERT INTO gaze_samples(session,run,host_ns,wall_ns,display,x,y,radius_pt,confidence,measurement) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)")?
                    .execute(params![
                        session,
                        run,
                        s.host_ns as i64,
                        s.wall_ns as i64,
                        s.display,
                        s.point.map(|p| p[0]),
                        s.point.map(|p| p[1]),
                        s.radius_pt,
                        s.confidence.clamp(0., 1.),
                        s.measurement.encode()
                    ])?;
            }
            Row::Gap(g) => {
                db.prepare_cached("INSERT INTO gaze_gaps(session,host_ns,wall_ns,reason) VALUES(?1,?2,?3,?4)")?
                    .execute(params![session, g.host_ns as i64, g.wall_ns as i64, g.reason.name()])?;
            }
            Row::Anchor(a) => {
                db.prepare_cached("INSERT INTO gaze_anchors(session,host_ns,wall_ns,display,x,y,kind,held_out) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)")?
                    .execute(params![session, a.host_ns as i64, a.wall_ns as i64, a.display, a.x, a.y, a.kind, a.held_out])?;
            }
            Row::Faces(f) => {
                db.prepare_cached("INSERT INTO face_counts(session,host_ns,wall_ns,faces) VALUES(?1,?2,?3,?4)")?
                    .execute(params![session, f.host_ns as i64, f.wall_ns as i64, f.faces])?;
            }
        }
    }
    Ok(())
}

/// Samples whose wall time is in `[from, to)`, oldest first, from runs no recompute superseded.
pub fn samples(db: &Connection, from_wall_ns: u64, to_wall_ns: u64) -> Result<Vec<Sample>> {
    let mut stmt = db.prepare_cached(
        "SELECT host_ns,wall_ns,display,x,y,radius_pt,confidence,measurement FROM gaze_samples WHERE wall_ns>=?1 AND wall_ns<?2 AND run NOT IN (SELECT supersedes FROM gaze_runs WHERE supersedes IS NOT NULL) ORDER BY wall_ns,id",
    )?;
    let rows = stmt.query_map(params![from_wall_ns as i64, to_wall_ns.min(i64::MAX as u64) as i64], |r| {
        Ok((
            r.get::<_, i64>(0)? as u64,
            r.get::<_, i64>(1)? as u64,
            r.get::<_, Option<u32>>(2)?,
            r.get::<_, Option<f64>>(3)?,
            r.get::<_, Option<f64>>(4)?,
            r.get::<_, Option<f64>>(5)?,
            r.get::<_, f64>(6)?,
            r.get::<_, Vec<u8>>(7)?,
        ))
    })?;
    let mut out = vec![];
    for row in rows {
        let (host_ns, wall_ns, display, x, y, radius_pt, confidence, m) = row?;
        let point = match (x, y) {
            (Some(x), Some(y)) => Some([x, y]),
            _ => None,
        };
        out.push(Sample { host_ns, wall_ns, display, point, radius_pt, confidence, measurement: Measurement::decode(&m)? });
    }
    Ok(out)
}

/// Gaps whose wall time is in `[from, to)`, oldest first.
pub fn gaps(db: &Connection, from_wall_ns: u64, to_wall_ns: u64) -> Result<Vec<Gap>> {
    let mut stmt = db.prepare_cached("SELECT host_ns,wall_ns,reason FROM gaze_gaps WHERE wall_ns>=?1 AND wall_ns<?2 ORDER BY wall_ns,id")?;
    let rows = stmt.query_map(params![from_wall_ns as i64, to_wall_ns.min(i64::MAX as u64) as i64], |r| {
        Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64, r.get::<_, String>(2)?))
    })?;
    let mut out = vec![];
    for row in rows {
        let (host_ns, wall_ns, reason) = row?;
        out.push(Gap { host_ns, wall_ns, reason: GapReason::parse(&reason)? });
    }
    Ok(out)
}

/// Anchors whose wall time is in `[from, to)`, oldest first.
pub fn anchors(db: &Connection, from_wall_ns: u64, to_wall_ns: u64) -> Result<Vec<Anchor>> {
    let mut stmt = db.prepare_cached("SELECT host_ns,wall_ns,display,x,y,kind,held_out FROM gaze_anchors WHERE wall_ns>=?1 AND wall_ns<?2 ORDER BY wall_ns,id")?;
    let rows = stmt.query_map(params![from_wall_ns as i64, to_wall_ns.min(i64::MAX as u64) as i64], |r| {
        Ok(Anchor {
            host_ns: r.get::<_, i64>(0)? as u64,
            wall_ns: r.get::<_, i64>(1)? as u64,
            display: r.get(2)?,
            x: r.get(3)?,
            y: r.get(4)?,
            kind: r.get(5)?,
            held_out: r.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Face counts whose wall time is in `[from, to)`, and the last one before it (what held at `from`).
pub fn face_counts(db: &Connection, from_wall_ns: u64, to_wall_ns: u64) -> Result<Vec<FaceCount>> {
    let read = |r: &rusqlite::Row<'_>| Ok(FaceCount { host_ns: r.get::<_, i64>(0)? as u64, wall_ns: r.get::<_, i64>(1)? as u64, faces: r.get(2)? });
    let mut out: Vec<FaceCount> = db
        .prepare_cached("SELECT host_ns,wall_ns,faces FROM face_counts WHERE wall_ns<?1 ORDER BY wall_ns DESC,id DESC LIMIT 1")?
        .query_row([from_wall_ns as i64], read)
        .optional()?
        .into_iter()
        .collect();
    let mut stmt = db.prepare_cached("SELECT host_ns,wall_ns,faces FROM face_counts WHERE wall_ns>=?1 AND wall_ns<?2 ORDER BY wall_ns,id")?;
    out.extend(stmt.query_map(params![from_wall_ns as i64, to_wall_ns.min(i64::MAX as u64) as i64], read)?.collect::<rusqlite::Result<Vec<_>>>()?);
    Ok(out)
}

/// The guided gaze calibrations' file under the archive root (`gaze::guided::Store`).
pub const CALIBRATION_FILE: &str = "gaze/calibration.json";
/// A copy of an unreadable calibration file, set aside by the gaze worker instead of being overwritten.
pub const CALIBRATION_UNREADABLE: &str = "gaze/calibration.json.unreadable";
/// The span assumed for a stored calibration that does not say when its frames were taken (a run is about 20 s).
pub const CALIBRATION_SPAN_NS: u64 = 60_000_000_000;
/// Whether a calibration taken over `[a, b]` meets the range `[from, to)`.
pub fn calibration_overlaps([a, b]: [u64; 2], from: u64, to: u64) -> bool {
    a < to && b >= from
}
/// When a stored calibration's frames were taken: its `taken_wall_ns`, else the span before its readout's time.
fn calibration_taken(entry: &serde_json::Value) -> Option<[u64; 2]> {
    if let Some([a, b]) = entry.get("taken_wall_ns").and_then(|t| t.as_array()).map(|t| t.iter().filter_map(|v| v.as_u64()).collect::<Vec<_>>()).and_then(|t| <[u64; 2]>::try_from(t).ok()) {
        return Some([a, b]);
    }
    let at = entry.get("readout")?.get("wall_ns")?.as_u64()?;
    Some([at.saturating_sub(CALIBRATION_SPAN_NS), at])
}
/// A `screen` forget of `[from, to)`: every guided calibration whose frames were taken in the range leaves
/// [`CALIBRATION_FILE`] (rewritten through a temporary file). A file that cannot be read cannot say when it was taken,
/// so it goes whole, as does a set-aside unreadable copy. `apply` false counts only. Returns the calibrations removed.
pub(crate) fn forget_calibrations(root: &Path, from: u64, to: u64, apply: bool) -> Result<u64> {
    let mut removed = 0;
    let unreadable = root.join(CALIBRATION_UNREADABLE);
    if unreadable.exists() {
        removed += 1;
        if apply {
            std::fs::remove_file(&unreadable)?;
        }
    }
    let path = root.join(CALIBRATION_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(removed),
        Err(e) => return Err(e.into()),
    };
    let parsed: Option<serde_json::Value> = serde_json::from_slice(&bytes).ok();
    let Some(mut file) = parsed.filter(|v| v.get("displays").is_some_and(|d| d.is_object())) else {
        if apply {
            std::fs::remove_file(&path)?;
        }
        return Ok(removed + 1);
    };
    // Both sections: `displays`, and `by_model` (each gaze model's own since 22 Nov; until 2 Dec a forget with the
    // camera off left those in the file until the gaze worker's next turn).
    let mut gone = 0u64;
    for section in ["displays", "by_model"] {
        let Some(entries) = file.get_mut(section).and_then(|d| d.as_object_mut()) else { continue };
        let keys: Vec<String> = entries.iter().filter(|(_, e)| calibration_taken(e).is_none_or(|t| calibration_overlaps(t, from, to))).map(|(k, _)| k.clone()).collect();
        gone += keys.len() as u64;
        if apply {
            for k in &keys {
                entries.remove(k);
            }
        }
    }
    if gone == 0 || !apply {
        return Ok(removed + gone);
    }
    let tmp = path.with_extension("json.forget");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&file)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(removed + gone)
}

/// The guided runs kept whole for training (module doc): one folder per run, its `dots.json` saying when it was
/// taken (`wall_from`, `wall_to`); a line per run in the manifest; a line per looked-at click in the clicks file.
pub const TRAINING_DIR: &str = "gaze/training";
pub const TRAINING_MANIFEST: &str = "gaze/training/manifest.jsonl";
pub const TRAINING_CLICKS: &str = "gaze/training/clicks.jsonl";
/// A `screen` forget of `[from, to)` in the training store: every run folder whose span meets it (or whose `dots.json`
/// cannot say when it was taken) goes, with its manifest line; every click line in the range (or unreadable) goes.
/// `apply` false counts only. Returns (runs and clicks removed, bytes freed).
pub(crate) fn forget_training(root: &Path, from: u64, to: u64, apply: bool) -> Result<(u64, u64)> {
    let dir = root.join(TRAINING_DIR);
    let Ok(entries) = std::fs::read_dir(&dir) else { return Ok((0, 0)) };
    let (mut removed, mut bytes) = (0u64, 0u64);
    let mut gone: Vec<String> = vec![];
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let span = std::fs::read(entry.path().join("dots.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).and_then(|v| Some([v.get("wall_from")?.as_u64()?, v.get("wall_to")?.as_u64()?]));
        if span.is_some_and(|t| !calibration_overlaps(t, from, to)) {
            continue;
        }
        let size: u64 = std::fs::read_dir(entry.path()).map(|d| d.flatten().filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0);
        removed += 1;
        bytes += size;
        gone.push(entry.file_name().to_string_lossy().into_owned());
        if apply {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    // The manifest drops the runs that went; the clicks file the clicks in the range.
    let keep_line = |path: &Path, keep: &dyn Fn(&serde_json::Value) -> bool| -> Result<(u64, u64)> {
        let Ok(text) = std::fs::read_to_string(path) else { return Ok((0, 0)) };
        let (mut kept, mut dropped, mut freed) = (String::new(), 0u64, 0u64);
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            if serde_json::from_str::<serde_json::Value>(line).ok().is_some_and(|v| keep(&v)) {
                kept.push_str(line);
                kept.push('\n');
            } else {
                dropped += 1;
                freed += line.len() as u64 + 1;
            }
        }
        if apply && dropped > 0 {
            let tmp = path.with_extension("jsonl.forget");
            std::fs::write(&tmp, kept)?;
            std::fs::rename(&tmp, path)?;
        }
        Ok((dropped, freed))
    };
    keep_line(&root.join(TRAINING_MANIFEST), &|v| v.get("run").and_then(|r| r.as_str()).is_some_and(|r| !gone.iter().any(|g| g == r)))?;
    let (clicks, freed) = keep_line(&root.join(TRAINING_CLICKS), &|v| v.get("wall_ns").and_then(|w| w.as_u64()).is_some_and(|w| w < from || w >= to))?;
    Ok((removed + clicks, bytes + freed))
}

/// Removes every gaze row whose wall time is in `[from, to)` in the caller's transaction (a forget's catalogue step).
/// Returns (table, rows, bytes) for each table that had any.
pub(crate) fn forget(db: &Connection, from_wall_ns: u64, to_wall_ns: u64) -> Result<Vec<(&'static str, u64, u64)>> {
    let mut out = vec![];
    for table in TABLES {
        let bytes: i64 = if *table == "gaze_samples" {
            db.query_row(
                "SELECT COALESCE(sum(length(measurement)),0) FROM gaze_samples WHERE wall_ns>=?1 AND wall_ns<?2",
                params![from_wall_ns as i64, to_wall_ns as i64],
                |r| r.get(0),
            )?
        } else {
            0
        };
        let rows = db.execute(&format!("DELETE FROM {table} WHERE wall_ns>=?1 AND wall_ns<?2"), params![from_wall_ns as i64, to_wall_ns as i64])?;
        if rows > 0 {
            out.push((*table, rows as u64, bytes as u64));
        }
    }
    Ok(out)
}

/// Where his attention was around one moment: the gaze samples of `[at - window, at]` with confidence at least
/// `MIN_CONFIDENCE`, each a Gaussian of σ = radius / 2.15 (its 90% circle), weighted by confidence and recency (the
/// newest weighs most, half-life a quarter of the window). The weighted mean is the centre; the pooled radius holds
/// 90% of the weighted samples' spread plus their own circles. Points are in the display's own points.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Attention {
    pub display: u32,
    /// Centre, in points of that display (top-left origin).
    pub x_pt: f64,
    pub y_pt: f64,
    /// The radius holding his gaze about 9 times in 10 over the window, in points.
    pub radius_pt: f64,
    /// Samples used and their mean confidence.
    pub samples: usize,
    pub confidence: f64,
}
/// The lowest confidence a sample needs to count toward attention (design §8).
pub const MIN_CONFIDENCE: f64 = 0.4;
/// The window an attention mark looks back over (design §8).
pub const ATTENTION_WINDOW_NS: u64 = 2_000_000_000;

/// Attention at `at_wall_ns` on the display it fell on most, from `samples` (any order). `display_size_pt` gives a
/// display's size in points (width, height); a display it does not know is skipped.
pub fn attention(samples: &[Sample], at_wall_ns: u64, window_ns: u64, display_size_pt: impl Fn(u32) -> Option<(f64, f64)>) -> Option<Attention> {
    let from = at_wall_ns.saturating_sub(window_ns);
    let half_life = (window_ns as f64 / 4.).max(1.);
    let mut by_display: std::collections::BTreeMap<u32, Vec<(f64, f64, f64, f64)>> = Default::default();
    for s in samples.iter().filter(|s| s.wall_ns >= from && s.wall_ns <= at_wall_ns && s.confidence >= MIN_CONFIDENCE) {
        let (Some(d), Some([x, y]), Some(r)) = (s.display, s.point, s.radius_pt) else { continue };
        let Some((w, h)) = display_size_pt(d) else { continue };
        let age = (at_wall_ns - s.wall_ns) as f64;
        let weight = s.confidence * 0.5f64.powf(age / half_life);
        by_display.entry(d).or_default().push((x * w, y * h, r, weight));
    }
    let (display, points) = by_display.into_iter().max_by(|a, b| {
        let wa: f64 = a.1.iter().map(|p| p.3).sum();
        let wb: f64 = b.1.iter().map(|p| p.3).sum();
        wa.total_cmp(&wb)
    })?;
    let total: f64 = points.iter().map(|p| p.3).sum();
    if total <= 0. {
        return None;
    }
    let cx = points.iter().map(|p| p.0 * p.3).sum::<f64>() / total;
    let cy = points.iter().map(|p| p.1 * p.3).sum::<f64>() / total;
    // Pooled spread: each sample's own variance (σ² = (r / 2.15)², the 90% circle of a 2-D normal) plus its distance
    // from the centre; the 90% radius of the pooled 2-D normal is 2.15 σ.
    let var = points.iter().map(|p| p.3 * ((p.2 / 2.15).powi(2) + ((p.0 - cx).powi(2) + (p.1 - cy).powi(2)) / 2.)).sum::<f64>() / total;
    let confidence = points.iter().map(|p| p.3).sum::<f64>() / points.len() as f64;
    Some(Attention { display, x_pt: cx, y_pt: cy, radius_pt: 2.15 * var.sqrt(), samples: points.len(), confidence: confidence.min(1.) })
}

/// How long his gaze rested in each active window over `[from, to)`: the input journal's `window` records say which
/// window was active and where, the gaze samples say whether he looked inside it. One entry per (app, title), longest
/// first. A sample counts for the time until the next one, at most a quarter second (a gap is not dwell).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Dwell {
    pub app: Option<String>,
    pub title: String,
    pub seconds: f64,
    /// The first and last wall time he looked at it in the range.
    pub first_wall_ns: u64,
    pub last_wall_ns: u64,
}
/// The longest a single sample counts toward dwell.
const DWELL_SLOT_NS: u64 = 250_000_000;

/// Dwell per window over `[from, to)`. `display_frame_pt` gives a display's frame in global points (x, y, w, h).
/// `matching`: only windows whose app or title contains it (case-insensitive); empty: every window.
pub fn dwell(db: &Connection, from_wall_ns: u64, to_wall_ns: u64, matching: &str, display_frame_pt: impl Fn(u32) -> Option<[f64; 4]>) -> Result<Vec<Dwell>> {
    let samples = samples(db, from_wall_ns, to_wall_ns)?;
    // The window active at `from` (the last change before it) and every change in the range.
    let mut windows: Vec<(u64, crate::input::Window)> = vec![];
    let before: Option<String> = db
        .prepare_cached("SELECT data FROM input_events WHERE kind='window' AND wall_ns<?1 ORDER BY wall_ns DESC,id DESC LIMIT 1")?
        .query_row([from_wall_ns as i64], |r| r.get(0))
        .optional()?;
    if let Some(Ok(crate::input::Event::Window { window })) = before.map(|d| serde_json::from_str::<crate::input::Event>(&d)) {
        windows.push((from_wall_ns, window));
    }
    for r in crate::input::range(db, from_wall_ns, to_wall_ns, &["window"])? {
        if let crate::input::Event::Window { window } = r.event {
            windows.push((r.wall_ns, window));
        }
    }
    let needle = matching.trim().to_lowercase();
    let mut out: Vec<Dwell> = vec![];
    let mut w = 0usize;
    for (i, s) in samples.iter().enumerate() {
        while w + 1 < windows.len() && windows[w + 1].0 <= s.wall_ns {
            w += 1;
        }
        let Some((since, win)) = windows.get(w) else { continue };
        if *since > s.wall_ns {
            continue;
        }
        let (Some(d), Some([x, y]), Some(frame)) = (s.display, s.point, win.frame) else { continue };
        let Some([dx, dy, dw, dh]) = display_frame_pt(d) else { continue };
        let (gx, gy) = (dx + x * dw, dy + y * dh);
        if !(gx >= frame[0] && gx < frame[0] + frame[2] && gy >= frame[1] && gy < frame[1] + frame[3]) {
            continue;
        }
        if !needle.is_empty() && !win.title.to_lowercase().contains(&needle) && !win.app.as_deref().unwrap_or("").to_lowercase().contains(&needle) {
            continue;
        }
        let next = samples.get(i + 1).map_or(s.wall_ns + DWELL_SLOT_NS, |n| n.wall_ns);
        let secs = (next.saturating_sub(s.wall_ns)).min(DWELL_SLOT_NS) as f64 / 1e9;
        match out.iter_mut().find(|e| e.app == win.app && e.title == win.title) {
            Some(e) => {
                e.seconds += secs;
                e.last_wall_ns = s.wall_ns;
            }
            None => out.push(Dwell { app: win.app.clone(), title: win.title.clone(), seconds: secs, first_wall_ns: s.wall_ns, last_wall_ns: s.wall_ns }),
        }
    }
    out.sort_by(|a, b| b.seconds.total_cmp(&a.seconds));
    Ok(out)
}

/// Spans of `[from, to)` when his gaze was inside a region of a display: a rectangle in that display's normalised
/// frame (x, y, w, h). Samples less than `join_ns` apart join one span. For "when did I look at the top left".
pub fn looked_at(db: &Connection, from_wall_ns: u64, to_wall_ns: u64, display: u32, region: [f64; 4], join_ns: u64) -> Result<Vec<(u64, u64)>> {
    ensure!(region[2] > 0. && region[3] > 0., "a region has a size");
    let mut spans: Vec<(u64, u64)> = vec![];
    for s in samples(db, from_wall_ns, to_wall_ns)? {
        let (Some(d), Some([x, y])) = (s.display, s.point) else { continue };
        if d != display || x < region[0] || x >= region[0] + region[2] || y < region[1] || y >= region[1] + region[3] {
            continue;
        }
        match spans.last_mut() {
            Some(last) if s.wall_ns.saturating_sub(last.1) <= join_ns => last.1 = s.wall_ns,
            _ => spans.push((s.wall_ns, s.wall_ns)),
        }
    }
    Ok(spans)
}

/// The gaze recorder's writer for one session: batches go to the store's writer as notes, in order with every other
/// write; nothing waits for their commit.
pub struct Writer {
    session: i64,
    run: i64,
    queue: crate::live::Queue,
}
impl Writer {
    /// Opens the writer and starts a live run of `model` (its version) under `calibration` (a short description).
    pub fn open(session: &Path, model: &str, model_version: &str, calibration: &str) -> Result<Self> {
        let (root, name) = store::locate(session)?;
        let queue = crate::live::Queue::shared(&root)?;
        let db = store::open(&root)?;
        let session = store::ensure_session(&db, &name)?;
        let (m, v, c) = (model.to_owned(), model_version.to_owned(), calibration.to_owned());
        let run = queue.call(move |db| begin_run(db, &m, &v, &c, false, None))?;
        Ok(Self { session, run, queue })
    }
    pub fn run(&self) -> i64 {
        self.run
    }
    /// Queues one batch; never waits for its commit.
    pub fn append(&self, rows: Vec<Row>) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let (session, run) = (self.session, self.run);
        self.queue.enqueue(move |db| insert(db, Some(session), run, &rows))
    }
    /// Waits until everything queued so far is committed (tests, and the recorder's stop).
    pub fn settle(&self) -> Result<()> {
        self.queue.call(|_| Ok(()))
    }
}

/// Reads a JSON-lines dump of `[from, to)` for the command line: samples, gaps, anchors and face counts, oldest first,
/// each line tagged with its `row` kind.
pub fn dump(db: &Connection, from_wall_ns: u64, to_wall_ns: u64, out: &mut impl std::io::Write) -> Result<usize> {
    let mut lines: Vec<(u64, serde_json::Value)> = vec![];
    for s in samples(db, from_wall_ns, to_wall_ns)? {
        let mut v = serde_json::to_value(&s)?;
        v["row"] = "sample".into();
        lines.push((s.wall_ns, v));
    }
    for g in gaps(db, from_wall_ns, to_wall_ns)? {
        let mut v = serde_json::to_value(&g)?;
        v["row"] = "gap".into();
        lines.push((g.wall_ns, v));
    }
    for a in anchors(db, from_wall_ns, to_wall_ns)? {
        let mut v = serde_json::to_value(&a)?;
        v["row"] = "anchor".into();
        lines.push((a.wall_ns, v));
    }
    for f in face_counts(db, from_wall_ns, to_wall_ns)?.into_iter().filter(|f| f.wall_ns >= from_wall_ns) {
        let mut v = serde_json::to_value(f)?;
        v["row"] = "faces".into();
        lines.push((f.wall_ns, v));
    }
    lines.sort_by_key(|l| l.0);
    for (_, v) in &lines {
        writeln!(out, "{v}")?;
    }
    Ok(lines.len())
}

/// Refuses a region outside the unit square (the command line and the agent's tool check it before reading).
pub fn check_region(region: [f64; 4]) -> Result<()> {
    if region.iter().any(|v| !v.is_finite()) || region[0] < 0. || region[1] < 0. || region[2] <= 0. || region[3] <= 0. || region[0] + region[2] > 1.0001 || region[1] + region[3] > 1.0001 {
        bail!("a region is x, y, width, height inside the display, each between 0 and 1");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(schema()).unwrap();
        db.execute_batch(crate::input::schema()).unwrap();
        db
    }
    pub(crate) fn sample(wall_ns: u64, x: f64, y: f64) -> Sample {
        Sample {
            host_ns: wall_ns / 2,
            wall_ns,
            display: Some(1),
            point: Some([x, y]),
            radius_pt: Some(200.),
            confidence: 0.9,
            measurement: Measurement {
                head: [0.1, -0.2, 0.0],
                face: [0.5, 0.4, 0.2, 0.3],
                origin_cm: [1., 2., 55.],
                pupils: [0.05, -0.02, 0.04, -0.01],
                openness: [0.3, 0.31],
                model: Some([0.4, 0.6]),
                landmarks: vec![[0.4, 0.4], [0.6, 0.4]],
            },
        }
    }

    #[test]
    fn a_measurement_round_trips_and_a_bad_one_is_refused() {
        let m = sample(1, 0., 0.).measurement;
        let bytes = m.encode();
        assert!(bytes.len() < 120, "compact: {} bytes", bytes.len());
        assert_eq!(Measurement::decode(&bytes).unwrap(), m);
        let bare = Measurement { model: None, landmarks: vec![], ..m };
        assert_eq!(Measurement::decode(&bare.encode()).unwrap(), bare);
        assert!(Measurement::decode(&bytes[..bytes.len() - 1]).is_err());
        assert!(Measurement::decode(&[9]).is_err());
    }

    #[test]
    fn rows_round_trip_by_wall_time_and_a_forget_removes_only_the_range() {
        let db = db();
        let run = begin_run(&db, "vision+blazegaze", "1", "clicks", false, None).unwrap();
        let mut rows: Vec<Row> = (0..10u64).map(|i| Row::Sample(sample(1_000 + i * 10, 0.1 * i as f64, 0.5))).collect();
        rows.push(Row::Gap(Gap { host_ns: 1, wall_ns: 1_025, reason: GapReason::NoFace }));
        rows.push(Row::Anchor(Anchor { host_ns: 1, wall_ns: 1_031, display: Some(1), x: 10., y: 20., kind: "click".into(), held_out: true }));
        rows.push(Row::Faces(FaceCount { host_ns: 1, wall_ns: 1_032, faces: 2 }));
        insert(&db, Some(1), run, &rows).unwrap();
        assert_eq!(samples(&db, 1_020, 1_050).unwrap().len(), 3);
        assert_eq!(samples(&db, 1_020, 1_030).unwrap()[0], sample(1_020, 0.2, 0.5));
        assert_eq!(gaps(&db, 0, 2_000).unwrap()[0].reason, GapReason::NoFace);
        assert!(anchors(&db, 0, 2_000).unwrap()[0].held_out);
        assert_eq!(face_counts(&db, 1_040, 2_000).unwrap()[0].faces, 2, "the count holding at the range's start");
        let removed = forget(&db, 1_020, 1_050).unwrap();
        let rows_of = |t: &str| removed.iter().find(|r| r.0 == t).map_or(0, |r| r.1);
        assert_eq!((rows_of("gaze_samples"), rows_of("gaze_gaps"), rows_of("gaze_anchors"), rows_of("face_counts")), (3, 1, 1, 1));
        assert!(samples(&db, 1_020, 1_050).unwrap().is_empty());
        assert!(gaps(&db, 0, 2_000).unwrap().is_empty() && anchors(&db, 0, 2_000).unwrap().is_empty());
        assert_eq!(samples(&db, 0, 2_000).unwrap().len(), 7, "the rest stays");
    }

    #[test]
    fn a_recompute_supersedes_its_run_and_readers_skip_the_old_one() {
        let db = db();
        let live = begin_run(&db, "vision", "1", "clicks", false, None).unwrap();
        insert(&db, None, live, &[Row::Sample(sample(10, 0.1, 0.1))]).unwrap();
        let redo = begin_run(&db, "unigaze", "1", "clicks", true, Some(live)).unwrap();
        insert(&db, None, redo, &[Row::Sample(sample(10, 0.7, 0.7))]).unwrap();
        let read = samples(&db, 0, 100).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].point, Some([0.7, 0.7]));
    }

    #[test]
    fn every_gap_reason_round_trips_by_name() {
        use GapReason::*;
        for r in [SeeingOff, CameraOff, LidClosed, CameraInUse, Dark, NoFace, NotAtScreen, Permission, Asleep, DiskFloor, OverBudget, Resumed] {
            assert_eq!(GapReason::parse(r.name()).unwrap(), r);
        }
        assert!(GapReason::parse("invented").is_err());
    }

    #[test]
    fn attention_centres_on_recent_confident_gaze_and_skips_the_doubtful() {
        let size = |d: u32| (d == 1).then_some((1000., 500.));
        let mut s = vec![sample(9_000_000_000, 0.5, 0.5), sample(9_500_000_000, 0.52, 0.5)];
        let mut doubtful = sample(9_800_000_000, 0.0, 0.0);
        doubtful.confidence = 0.2;
        s.push(doubtful);
        let a = attention(&s, 10_000_000_000, ATTENTION_WINDOW_NS, size).unwrap();
        assert_eq!(a.samples, 2, "the doubtful sample does not count");
        assert!((a.x_pt - 512.).abs() < 10. && (a.y_pt - 250.).abs() < 1., "{a:?}");
        assert!(a.radius_pt >= 199. && a.radius_pt < 260., "pooled radius {a:?}");
        assert!(attention(&s, 30_000_000_000, ATTENTION_WINDOW_NS, size).is_none(), "nothing in the window");
        assert!(attention(&s, 10_000_000_000, ATTENTION_WINDOW_NS, |_| None).is_none(), "unknown display");
    }

    #[test]
    fn dwell_counts_gaze_inside_the_active_window_and_search_finds_it() {
        let db = db();
        let run = begin_run(&db, "vision", "1", "clicks", false, None).unwrap();
        let win = |title: &str, frame| crate::input::Window { app: Some("com.apple.Safari".into()), window_id: Some(1), title: title.into(), frame: Some(frame) };
        crate::input::insert(&db, None, &[
            crate::input::Record { host_ns: 0, wall_ns: 0, event: crate::input::Event::Window { window: win("Docs", [0., 0., 500., 500.]) } },
            crate::input::Record { host_ns: 0, wall_ns: 5_000_000_000, event: crate::input::Event::Window { window: win("Mail", [500., 0., 500., 500.]) } },
        ])
        .unwrap();
        // 4 s looking at the left half (Docs active), then 2 s at the right half with Mail active.
        let mut rows = vec![];
        for i in 0..40u64 {
            rows.push(Row::Sample(sample(1_000_000_000 + i * 100_000_000, 0.25, 0.4)));
        }
        for i in 0..20u64 {
            rows.push(Row::Sample(sample(6_000_000_000 + i * 100_000_000, 0.75, 0.4)));
        }
        insert(&db, None, run, &rows).unwrap();
        let frame = |d: u32| (d == 1).then_some([0., 0., 1000., 1000.]);
        let all = dwell(&db, 0, 10_000_000_000, "", frame).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].title, "Docs");
        assert!((all[0].seconds - 4.0).abs() < 0.2, "{all:?}");
        assert!((all[1].seconds - 2.0).abs() < 0.3, "{all:?}");
        let mail = dwell(&db, 0, 10_000_000_000, "mail", frame).unwrap();
        assert_eq!(mail.len(), 1);
        let spans = looked_at(&db, 0, 10_000_000_000, 1, [0.5, 0., 0.5, 1.], 500_000_000).unwrap();
        assert_eq!(spans, vec![(6_000_000_000, 7_900_000_000)]);
        assert!(check_region([0.5, 0., 0.6, 1.]).is_err());
    }

    /// Bug note 2026-12-01T10-26-07: a `screen` forget removes the training runs and looked-at clicks taken in its range
    /// (a run whose dots.json cannot say when goes too), a dry run only counts, and the rest stays.
    #[test]
    fn a_forget_removes_the_training_runs_and_clicks_in_its_range() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(TRAINING_DIR);
        let run = |name: &str, span: Option<[u64; 2]>| {
            let d = dir.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("camera.hevc"), vec![7u8; 1000]).unwrap();
            let dots = match span {
                Some([a, b]) => format!("{{\"run\":\"{name}\",\"wall_from\":{a},\"wall_to\":{b}}}"),
                None => "not json".into(),
            };
            std::fs::write(d.join("dots.json"), dots).unwrap();
            format!("{{\"run\":\"{name}\",\"wall_from\":0,\"wall_to\":0}}\n")
        };
        let manifest = run("early", Some([100, 200])) + &run("late", Some([1000, 1100])) + &run("broken", None);
        std::fs::write(root.path().join(TRAINING_MANIFEST), manifest).unwrap();
        std::fs::write(root.path().join(TRAINING_CLICKS), "{\"wall_ns\":150}\n{\"wall_ns\":1050}\n").unwrap();
        let (n, bytes) = forget_training(root.path(), 120, 500, false).unwrap();
        assert_eq!(n, 3, "early, broken and one click");
        assert!(bytes >= 2000);
        assert!(dir.join("early").exists() && dir.join("broken").exists(), "a dry run only counts");
        forget_training(root.path(), 120, 500, true).unwrap();
        assert!(!dir.join("early").exists() && !dir.join("broken").exists() && dir.join("late").exists());
        let left = std::fs::read_to_string(root.path().join(TRAINING_MANIFEST)).unwrap();
        assert_eq!(left.lines().collect::<Vec<_>>(), vec!["{\"run\":\"late\",\"wall_from\":0,\"wall_to\":0}"]);
        assert_eq!(std::fs::read_to_string(root.path().join(TRAINING_CLICKS)).unwrap(), "{\"wall_ns\":1050}\n");
        assert_eq!(forget_training(root.path(), 120, 500, true).unwrap(), (0, 0), "nothing left in the range");
    }

    /// A forget with the camera off reaches each gaze model's own calibrations (`by_model`) in the file too.
    #[test]
    fn a_forget_removes_the_per_model_calibrations_in_its_range() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("gaze")).unwrap();
        let file = serde_json::json!({
            "displays": { "a": { "taken_wall_ns": [100, 200] } },
            "by_model": { "m\u{1f}a": { "taken_wall_ns": [150, 250] }, "m\u{1f}b": { "taken_wall_ns": [1000, 1100] } }
        });
        std::fs::write(root.path().join(CALIBRATION_FILE), serde_json::to_vec(&file).unwrap()).unwrap();
        assert_eq!(forget_calibrations(root.path(), 120, 500, true).unwrap(), 2);
        let left: serde_json::Value = serde_json::from_slice(&std::fs::read(root.path().join(CALIBRATION_FILE)).unwrap()).unwrap();
        assert!(left["displays"].as_object().unwrap().is_empty());
        assert_eq!(left["by_model"].as_object().unwrap().keys().collect::<Vec<_>>(), vec!["m\u{1f}b"]);
    }
}
