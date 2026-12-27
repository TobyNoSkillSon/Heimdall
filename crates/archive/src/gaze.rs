//! The gaze track of Seeing's camera: where on the screen Toby looked, sample by sample, kept in full for good (17 Nov:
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
//! - `gaze_anchors`: the clicks the calibration learned from (time, display, point; held out or fitted); a click's
//!   anchor goes when its pre-click look meets the range ([`anchor_evidence`]), its instant in it or not;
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
use anyhow::{bail, ensure, Context, Result};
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
/// How far before its instant a click anchor's camera evidence can reach (bug note 2026-12-13T20-27-27): the recorder
/// judges a click looked-at from the gaze `gaze::calibrate::FIX_FROM_NS` (0.5 s) before it and fits it on the
/// measurement nearest 0.1 s before it within 0.3 s, so nothing older than 0.5 s. The gaze crate asserts its constants
/// stay within these (`recorder.rs`).
pub const CLICK_LOOK_BEFORE_NS: u64 = 500_000_000;
/// How far after its instant a looked-at click (`kind` "click") can rest on a measurement: 0.3 s - 0.1 s. A
/// "click-unlooked" anchor rests only on the look before it.
pub const CLICK_LOOK_AFTER_NS: u64 = 200_000_000;
/// The wall-clock span of camera evidence a gaze anchor of `kind` at `wall_ns` may rest on, inclusive: a click's
/// pre-click look (and, for a looked-at click, the measurement it was fitted on) as well as its instant; any other
/// anchor (a guided dot) its instant only.
pub fn anchor_evidence(kind: &str, wall_ns: u64) -> [u64; 2] {
    match kind {
        "click" => [wall_ns.saturating_sub(CLICK_LOOK_BEFORE_NS), wall_ns.saturating_add(CLICK_LOOK_AFTER_NS)],
        "click-unlooked" => [wall_ns.saturating_sub(CLICK_LOOK_BEFORE_NS), wall_ns],
        _ => [wall_ns, wall_ns],
    }
}
/// SQL for `anchor_evidence` meeting `[?1, ?2)` on a `gaze_anchors` row.
const ANCHOR_MEETS: &str = "wall_ns-CASE WHEN kind IN ('click','click-unlooked') THEN 500000000 ELSE 0 END<?2 AND wall_ns+CASE WHEN kind='click' THEN 200000000 ELSE 0 END>=?1";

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
    /// The camera runs but Camera ▸ Eye Tracking is off: footage only, no gaze is computed (Toby, 22 Nov 19:41).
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
    // A click anchor's pre-click look can reach into a range that ended before its instant (bug note
    // 2026-12-13T20-27-27), so ranges are read over its whole evidence.
    let forgotten = crate::input::forgotten_screen_ranges_between(db, lo.saturating_sub(CLICK_LOOK_BEFORE_NS), hi.saturating_add(CLICK_LOOK_AFTER_NS))?;
    let kept = rows.iter().filter(|r| {
        !forgotten.iter().any(|&(from, to)| match r {
            Row::Anchor(a) => calibration_overlaps(anchor_evidence(&a.kind, a.wall_ns), from, to),
            _ => (from..to).contains(&r.wall_ns()),
        })
    });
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
/// Untimed or unreadable legacy copies cannot be assigned to any range.
pub(crate) fn forget_calibrations(root: &Path, from: u64, to: u64, apply: bool) -> Result<(u64, u64)> {
    let mut undated = u64::from(root.join(CALIBRATION_UNREADABLE).try_exists()?);
    let path = root.join(CALIBRATION_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, undated)),
        Err(e) => return Err(e.into()),
    };
    let mut file:serde_json::Value=serde_json::from_slice(&bytes)?;
    ensure!(file["displays"].is_object(),"Unreadable gaze calibration store");
    // Both sections: `displays`, and `by_model` (each gaze model's own since 22 Nov; until 2 Dec a forget with the
    // camera off left those in the file until the gaze worker's next turn).
    let mut gone = 0u64;

    for section in ["displays", "by_model"] {
        let Some(section) = file.get_mut(section) else { continue };
        let entries = section.as_object_mut().context("Unreadable gaze calibration section")?;
        let mut keys=vec![];
        for (key,value) in entries.iter() {
            // A readout may be from a later session. Preserve legacy entries and disclose
            // them rather than use that unrelated time to decide erasure.
            let Some(span) = serde_json::from_value::<[u64; 2]>(value["taken_wall_ns"].clone())
                .ok().filter(|[a, b]| *a > 0 && a <= b) else {
                undated += 1;
                continue;
            };
            if calibration_overlaps(span,from,to) {keys.push(key.clone())}
        }
        gone += keys.len() as u64;
        if apply {
            for k in &keys {
                entries.remove(k);
            }
        }
    }
    if gone == 0 || !apply {
        return Ok((gone, undated));
    }
    let tmp = path.with_extension("json.forget");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&file)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok((gone, undated))
}

/// The guided runs kept whole for training (module doc): one folder per run, its `dots.json` saying when it was
/// taken (`wall_from`, `wall_to`); a line per run in the manifest; a line per looked-at click in the clicks file.
pub const TRAINING_DIR: &str = "gaze/training";
pub const TRAINING_MANIFEST: &str = "gaze/training/manifest.jsonl";
pub const TRAINING_CLICKS: &str = "gaze/training/clicks.jsonl";
/// Serialize complete copies and click appends against Forget, including other lab processes.
/// The directory itself is the lock, so dry runs do not create or alter any file.
pub fn training_lock(root: &Path) -> Result<std::fs::File> {
    let dir = std::fs::File::open(root.join(TRAINING_DIR))?;
    dir.lock()?;
    Ok(dir)
}
/// A broad deletion cannot infer that an unreadable run belongs to the
/// requested period. The training store stays intact until timing is known.
#[cfg(test)]
pub(crate) fn validate_training_times(root:&Path)->Result<()> {
    let dir=root.join(TRAINING_DIR);
    if !dir.try_exists()? {return Ok(())}
    let _guard=training_lock(root)?;
    validate_locked(root,&dir)
}
fn validate_locked(root:&Path,dir:&Path)->Result<()> {
    for item in std::fs::read_dir(dir)? {
        let item=item?;
        ensure!(!item.file_type()?.is_symlink(), "Unexpected link in gaze training");
        if item.file_type()?.is_dir() {
            if std::fs::read_dir(item.path())?.next().is_none() { continue; }
            ensure!(training_run_span(&item.path()).is_some(),"Cannot safely date a gaze training run");
        }
    }
    for file in [TRAINING_CLICKS,TRAINING_MANIFEST] {
        let path=root.join(file);
        if !path.try_exists()? {continue}
        for line in std::fs::read_to_string(path)?.lines().filter(|l|!l.trim().is_empty()) {
            if file == TRAINING_CLICKS {
                ensure!(visit_clicks(line.as_bytes(), |_, _| {}).is_some(), "Cannot safely date gaze records");
            } else {
                let v: serde_json::Value = serde_json::from_str(line)?;
                ensure!(v["run"].is_string(), "Cannot safely date gaze records");
            }
        }
    }
    Ok(())
}
/// A `screen` forget of `[from, to)` in the training store: every run folder whose span meets it goes with its manifest line.
/// Unreadable records block the cut before any run is removed.
/// `apply` false counts only. Returns (runs and clicks removed, bytes freed).
pub(crate) fn forget_training(root: &Path, from: u64, to: u64, apply: bool) -> Result<(u64, u64)> {
    let (n, bytes, _) = clean_training(root, from, to, apply, true)?;
    Ok((n, bytes))
}

/// Recorder callers require a fully validated snapshot. A catalogue Forget
/// can instead report partial cleanup and retry unknown records on reopen.
/// In either mode a record without provenance is never erased by inference.
pub(crate) fn clean_training(root: &Path, from: u64, to: u64, apply: bool, strict: bool) -> Result<(u64, u64, u64)> {
    let dir = root.join(TRAINING_DIR);
    if !dir.try_exists()? { return Ok((0, 0, 0)) }
    ensure!(dir.symlink_metadata()?.is_dir(), "Invalid gaze training directory");
    let _guard = training_lock(root)?;
    if strict { validate_locked(root,&dir)?; }
    let mut unknown = 0u64;
    let mut present = std::collections::HashMap::new();
    let entries = std::fs::read_dir(&dir)?;
    let (mut removed, mut bytes) = (0u64, 0u64);
    let mut gone: Vec<String> = vec![];
    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() { unknown += 1; continue; }
        if !kind.is_dir() { continue; }
        let Ok(name) = entry.file_name().into_string() else { unknown += 1; continue };
        // Review 13 Dec, item 1: the run's real extent, not its planned window (the copy starts at an earlier keyframe).
        // An unreadable folder is an unknown record, never a reason to keep a known run (strict refused it above).
        match std::fs::read_dir(entry.path()).map(|mut d| d.next().is_none()) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(_) => { unknown += 1; continue; }
        }
        let timing = training_run_span(&entry.path());
        present.insert(name.clone(), timing);
        let Some(span) = timing else {
            unknown += 1;
            continue;
        };
        if !calibration_overlaps(span, from, to) {
            continue;
        }
        let size: u64 = std::fs::read_dir(entry.path()).map(|d| d.flatten().filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0);
        removed += 1;
        bytes += size;
        gone.push(name);
    }
    // Plan both rewrites under the lock before changing either file.
    let mut stale = Vec::new();
    let mut rewrites = Vec::new();
    let mut blocked: Vec<(std::path::PathBuf, u64)> = Vec::new();
    let staging = root.join(TRAINING_MANIFEST).with_extension("jsonl.writing");
    if is_regular(&staging)? == Some(true) { stale.push(staging); }
    // A torn line must survive byte for byte, including invalid UTF-8.
    // Never use manifest text as a filesystem path. A row for a lost
    // directory has its own wall interval and can be removed independently.
    let mut clean_lines = |path: &Path, manifest: bool| -> Result<(u64, u64)> {
        let tmp = path.with_extension("jsonl.forget");
        let canonical = is_regular(path)? == Some(true);
        // Never follow the staging path: a link (even a dangling one) or a
        // folder there is not ours to remove or write through. It blocks
        // only this file's rewrite; known runs and the other file go on.
        // Review 14 Dec: the file is still read, so dated rows it holds in
        // range are reported as a blocked rewrite, never as untimed records.
        let staged = is_regular(&tmp)?;
        match staged {
            None => {}
            // A failed rewrite cannot be authoritative until the rename.
            Some(true) if canonical => stale.push(tmp),
            Some(true) | Some(false) => unknown += 1,
        }
        if !canonical { return Ok((0, 0)); }
        let bytes = std::fs::read(path)?;
        let mut keep = Vec::new();
        let mut dropped = 0;
        for raw in bytes.split_inclusive(|&b| b == b'\n') {
            if raw.iter().all(u8::is_ascii_whitespace) { keep.extend_from_slice(raw); continue; }
            // Old appenders could lose just the newline before the next click.
            // Accept only a complete stream of dated objects. Never search a
            // damaged JSON fragment for a plausible nested measurement.
            if !manifest {
                let before = keep.len();
                let mut count = 0;
                let tail = visit_clicks(raw, |span, bytes| {
                    if calibration_overlaps(span, from, to) { count += 1; }
                    else { keep.extend_from_slice(bytes); }
                });
                if let Some(tail) = tail {
                    dropped += count;
                    if keep.len() > before { keep.extend_from_slice(tail); }
                } else {
                    unknown += 1;
                    keep.truncate(before);
                    keep.extend_from_slice(raw);
                }
                continue;
            }
            let remove = serde_json::from_slice::<serde_json::Value>(raw).ok().and_then(|v| {
                let run = v.get("run")?.as_str()?;
                let folder = present.get(run);
                let dates = v["wall_from"].as_u64().zip(v["wall_to"].as_u64());
                if let Some((a, b)) = dates.filter(|&(a, b)| a > 0 && a <= b) {
                    // A dated index entry is evidence about itself even if its
                    // folder is broken. A reused name alone cannot link a row
                    // outside the actual run to that run's earlier keyframe.
                    if calibration_overlaps([a, b], from, to) { return Some(true); }
                    if !matches!(folder, Some(Some([lo, hi])) if *lo <= a && b <= *hi) {
                        return Some(false);
                    }
                }
                folder.map(|_| gone.iter().any(|g| g == run))
            });
            match remove {
                Some(true) => dropped += 1,
                other => {
                    if other.is_none() { unknown += 1; }
                    keep.extend_from_slice(raw);
                }
            }
        }
        if staged == Some(false) {
            if dropped > 0 { blocked.push((path.to_owned(), dropped)); }
            return Ok((0, 0));
        }
        let freed = (bytes.len() - keep.len()) as u64;
        if apply && dropped > 0 { rewrites.push((path.to_owned(), keep)); }
        Ok((dropped, freed))
    };
    let (_, manifest_bytes) = clean_lines(&root.join(TRAINING_MANIFEST), true)?;
    let (clicks, freed) = clean_lines(&root.join(TRAINING_CLICKS), false)?;
    ensure!(!strict || unknown == 0, "Unverified gaze records remain");
    // Remove the index first. On interruption the remaining directories
    // are still discoverable by the next scan even without manifest rows.
    if apply {
        use std::io::Write;
        for path in stale { std::fs::remove_file(path)?; }
        for (path, keep) in rewrites {
            let tmp = path.with_extension("jsonl.forget");
            let mut file = std::fs::File::create_new(&tmp)?;
            file.write_all(&keep)?;
            file.sync_all()?;
            std::fs::rename(tmp, path)?;
        }
        for name in gone {std::fs::remove_dir_all(dir.join(name))?;}
    }
    // Every independent known copy is gone by now; dated rows behind a blocked
    // staging path stay a hard failure so the range is retried, not settled.
    if !blocked.is_empty() {
        let records = blocked.iter().map(|(_, n)| n).sum();
        return Err(BlockedRewrite { paths: blocked.into_iter().map(|(p, _)| p).collect(), records }.into());
    }
    Ok((removed + clicks, bytes + freed + manifest_bytes, unknown))
}

/// A tolerant cleanup that removed every other known copy but could not rewrite `paths`, because each one's
/// `.jsonl.forget` staging path is a link or not a regular file (review 14 Dec). `records` dated rows inside the range
/// stay in those files until the staging path is restored; the link is never followed or removed.
#[derive(Debug)]
pub struct BlockedRewrite {
    pub paths: Vec<std::path::PathBuf>,
    pub records: u64,
}
impl std::fmt::Display for BlockedRewrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<String> = self.paths.iter().map(|p| p.display().to_string()).collect();
        write!(f, "{} dated gaze training records kept: rewrite blocked by a non-regular staging path beside {}", self.records, names.join(", "))
    }
}
impl std::error::Error for BlockedRewrite {}

/// A `screen` forget of `[from, to)` applied to the training store alone: what the gaze recorder calls when a run it
/// just wrote turns out to reach into a range forgotten while it waited (review 13 Dec 2026, item 1).
pub fn forget_training_range(root: &Path, from: u64, to: u64) -> Result<(u64, u64)> {
    forget_training(root, from, to, true)
}

/// The recorder's cleanup of a `screen` forget of `[from, to)` (review 14 Dec): removes only runs, manifest rows and
/// clicks whose time it verified to meet the range, and keeps every record it cannot date, so an unrelated torn click,
/// orphan folder or blocked staging path never keeps a known forgotten run on disk. Returns (runs and clicks
/// removed, bytes freed, records kept unverified). Dated rows behind a blocked staging path fail with
/// [`BlockedRewrite`] after everything else is removed, so the caller retries. Strict callers keep `forget_training_range`.
pub fn forget_known_training_range(root: &Path, from: u64, to: u64) -> Result<(u64, u64, u64)> {
    clean_training(root, from, to, true, false)
}

/// `Some(true)` for a regular file, `Some(false)` for anything else (links are not followed), `None` when absent.
fn is_regular(path: &Path) -> Result<Option<bool>> {
    match path.symlink_metadata() {
        Ok(meta) => Ok(Some(meta.is_file())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The wall-time span a kept training run really holds (review 13 Dec 2026, item 1): its planned window
/// (`dots.json` `wall_from`..`wall_to`), widened to every copied camera frame (`host_ns.json`: the copy starts at the
/// last keyframe at or before the window, so its first frames can be seconds older) and every copied gaze sample
/// (`samples.jsonl` `wall_ns`). New copies record inclusive camera coverage from the source epochs.
/// Older copies only have frame starts relative to the run clock. If timing cannot be established,
/// return `None` to stop the cut.
pub fn training_run_span(dir: &Path) -> Option<[u64; 2]> {
    for name in ["writing-span.json", "dots.json", "host_ns.json", "samples.jsonl"] {
        match dir.join(name).symlink_metadata() {
            Ok(meta) if !meta.is_file() => return None,
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return None,
            _ => {}
        }
    }
    let pending = dir.join("writing-span.json");
    if pending.try_exists().ok()? {
        let [lo, hi]: [u64; 2] = serde_json::from_slice(&std::fs::read(pending).ok()?).ok()?;
        return (lo > 0 && lo <= hi).then_some([lo, hi]);
    }
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("dots.json")).ok()?).ok()?;
    let (wall_from, wall_to) = (v.get("wall_from")?.as_u64()?, v.get("wall_to")?.as_u64()?);
    let host_from = v.get("host_from").and_then(serde_json::Value::as_u64);
    let host_to = v.get("host_to").and_then(serde_json::Value::as_u64);
    let (mut lo, mut hi) = (wall_from, wall_to);
    if lo == 0 || lo > hi { return None; }
    let frames = dir.join("host_ns.json");
    if let Some(span) = v.get("camera_wall_span") {
        let [first, last]: [u64; 2] = serde_json::from_value(span.clone()).ok()?;
        if first == 0 || last < first { return None; }
        lo = lo.min(first);
        hi = hi.max(last);
    } else if frames.try_exists().ok()? {
        let b = std::fs::read(frames).ok()?;
        let hosts: Vec<u64> = serde_json::from_slice(&b).ok()?;
        if let (Some(first), Some(last)) = (hosts.iter().min(), hosts.iter().max()) {
            let hf = host_from?;
            let ht = host_to?;
            if ht < hf { return None; }
            lo = wall_from.checked_sub(hf.saturating_sub(*first))?;
            hi = wall_to.checked_add(last.saturating_sub(ht))?;
        }
    }
    let samples = dir.join("samples.jsonl");
    if samples.try_exists().ok()? {
        let text = std::fs::read_to_string(samples).ok()?;
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let w = serde_json::from_str::<serde_json::Value>(line).ok()?.get("wall_ns")?.as_u64()?;
            lo = lo.min(w);
            hi = hi.max(w);
        }
    }
    (lo > 0).then_some([lo, hi])
}

/// Return the untouched trailing whitespace only after validating the whole
/// line. Callers must discard any provisional edits on a damaged tail.
fn visit_clicks(raw: &[u8], mut visit: impl FnMut([u64; 2], &[u8])) -> Option<&[u8]> {
    let mut stream = serde_json::Deserializer::from_slice(raw).into_iter::<serde_json::Value>();
    let mut offset = 0;
    while let Some(value) = stream.next() {
        let span = click_span(&value.ok()?)?;
        let end = stream.byte_offset();
        visit(span, &raw[offset..end]);
        offset = end;
    }
    (offset > 0).then_some(&raw[offset..])
}

/// A kept click's wall-time span: from its oldest stored measurement (each frame's host time, moved onto the click's
/// wall clock) to the click. `None` when unreadable.
pub fn click_span(v: &serde_json::Value) -> Option<[u64; 2]> {
    let wall = v.get("wall_ns")?.as_u64()?;
    let mut lo = wall;
    if let Some(frames) = v.get("frames") {
        for frame in frames.as_array()? {
            let age = v.get("host_ns")?.as_u64()?.checked_sub(frame.get("host_ns")?.as_u64()?)?;
            lo = lo.min(wall.checked_sub(age)?);
        }
    }
    (lo > 0).then_some([lo, wall])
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
        // A click anchor goes when its pre-click look meets the range, its instant in it or not (bug note
        // 2026-12-13T20-27-27, `anchor_evidence`); every other row by its own wall time.
        let meets = if *table == "gaze_anchors" { ANCHOR_MEETS } else { "wall_ns>=?1 AND wall_ns<?2" };
        let rows = db.execute(&format!("DELETE FROM {table} WHERE {meets}"), params![from_wall_ns as i64, to_wall_ns as i64])?;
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

#[cfg(test)]
thread_local! {
    static LOOKED_AT_ROWS_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Dwell per window over `[from, to)`. `display_frame_pt` gives a display's frame in global points (x, y, w, h).
/// `matching`: only windows whose app or title contains it (case-insensitive); empty: every window.
pub fn dwell(db: &Connection, from_wall_ns: u64, to_wall_ns: u64, matching: &str, display_frame_pt: impl Fn(u32) -> Option<[f64; 4]>) -> Result<Vec<Dwell>> {
    // The window active at `from` (the last change before it) and every change in the range.
    let needle = matching.trim().to_lowercase();
    let window_matches = |win: &crate::input::Window| -> bool {
        needle.is_empty()
            || win.title.to_lowercase().contains(&needle)
            || win.app.as_deref().unwrap_or("").to_lowercase().contains(&needle)
    };
    let mut windows: Vec<(u64, crate::input::Window, bool, Option<usize>)> = vec![];
    let before: Option<String> = db
        .prepare_cached("SELECT data FROM input_events WHERE kind='window' AND wall_ns<?1 ORDER BY wall_ns DESC,id DESC LIMIT 1")?
        .query_row([from_wall_ns as i64], |r| r.get(0))
        .optional()?;
    if let Some(Ok(crate::input::Event::Window { window })) = before.map(|d| serde_json::from_str::<crate::input::Event>(&d)) {
        let matched = window_matches(&window);
        windows.push((from_wall_ns, window, matched, None));
    }
    for r in crate::input::range(db, from_wall_ns, to_wall_ns, &["window"])? {
        if let crate::input::Event::Window { window } = r.event {
            let matched = window_matches(&window);
            windows.push((r.wall_ns, window, matched, None));
        }
    }
    if windows.is_empty() {
        return Ok(vec![]);
    }
    let mut out: Vec<Dwell> = vec![];
    let mut out_by_key: std::collections::HashMap<(Option<String>, String), usize> = std::collections::HashMap::new();
    let mut display_frames: Vec<(u32, Option<[f64; 4]>)> = Vec::new();
    let mut w = 0usize;
    let mut process = |wall_ns: u64, display: Option<u32>, point: Option<[f64; 2]>, next_wall_ns: u64| {
        while w + 1 < windows.len() && windows[w + 1].0 <= wall_ns {
            w += 1;
        }
        let (since, win, matched, cached_idx) = &mut windows[w];
        if *since > wall_ns || !*matched {
            return;
        }
        let (Some(d), Some([x, y]), Some(frame)) = (display, point, win.frame) else { return };
        let dframe = match display_frames.iter().find(|(id, _)| *id == d) {
            Some((_, f)) => *f,
            None => {
                let f = display_frame_pt(d);
                display_frames.push((d, f));
                f
            }
        };
        let Some([dx, dy, dw, dh]) = dframe else { return };
        let (gx, gy) = (dx + x * dw, dy + y * dh);
        if !(gx >= frame[0] && gx < frame[0] + frame[2] && gy >= frame[1] && gy < frame[1] + frame[3]) {
            return;
        }
        let secs = (next_wall_ns.saturating_sub(wall_ns)).min(DWELL_SLOT_NS) as f64 / 1e9;
        let idx = match *cached_idx {
            Some(i) => i,
            None => {
                let key = (win.app.clone(), win.title.clone());
                let i = *out_by_key.entry(key).or_insert_with(|| {
                    let i = out.len();
                    out.push(Dwell {
                        app: win.app.clone(),
                        title: win.title.clone(),
                        seconds: 0.0,
                        first_wall_ns: wall_ns,
                        last_wall_ns: wall_ns,
                    });
                    i
                });
                *cached_idx = Some(i);
                i
            }
        };
        let e = &mut out[idx];
        e.seconds += secs;
        e.last_wall_ns = wall_ns;
    };
    // Stream only (wall_ns, display, x, y) with 1-row lookahead, skipping the 220-byte measurement BLOB and Vec<Sample>.
    let mut stmt = db.prepare_cached(
        "SELECT wall_ns,display,x,y FROM gaze_samples WHERE wall_ns>=?1 AND wall_ns<?2 AND run NOT IN (SELECT supersedes FROM gaze_runs WHERE supersedes IS NOT NULL) ORDER BY wall_ns,id",
    )?;
    let mut rows = stmt.query(params![from_wall_ns as i64, to_wall_ns.min(i64::MAX as u64) as i64])?;
    let mut prev: Option<(u64, Option<u32>, Option<[f64; 2]>)> = None;
    while let Some(r) = rows.next()? {
        let wall_ns = r.get::<_, i64>(0)? as u64;
        let display: Option<u32> = r.get(1)?;
        let point = match (r.get::<_, Option<f64>>(2)?, r.get::<_, Option<f64>>(3)?) {
            (Some(x), Some(y)) => Some([x, y]),
            _ => None,
        };
        if let Some((pw, pd, pp)) = prev.replace((wall_ns, display, point)) {
            process(pw, pd, pp, wall_ns);
        }
    }
    if let Some((pw, pd, pp)) = prev {
        process(pw, pd, pp, pw + DWELL_SLOT_NS);
    }
    out.sort_by(|a, b| b.seconds.total_cmp(&a.seconds));
    Ok(out)
}

/// Spans of `[from, to)` when his gaze was inside a region of a display: a rectangle in that display's normalised
/// frame (x, y, w, h). Samples less than `join_ns` apart join one span. For "when did I look at the top left".
pub fn looked_at(db: &Connection, from_wall_ns: u64, to_wall_ns: u64, display: u32, region: [f64; 4], join_ns: u64) -> Result<Vec<(u64, u64)>> {
    ensure!(region[2] > 0. && region[3] > 0., "a region has a size");
    let mut stmt = db.prepare_cached(
        "SELECT wall_ns FROM gaze_samples WHERE wall_ns>=?1 AND wall_ns<?2 AND display=?3 AND x>=?4 AND x<?5 AND y>=?6 AND y<?7 AND run NOT IN (SELECT supersedes FROM gaze_runs WHERE supersedes IS NOT NULL) ORDER BY wall_ns,id",
    )?;
    let mut rows = stmt.query(params![
        from_wall_ns as i64,
        to_wall_ns.min(i64::MAX as u64) as i64,
        display,
        region[0],
        region[0] + region[2],
        region[1],
        region[1] + region[3],
    ])?;
    let mut spans: Vec<(u64, u64)> = vec![];
    while let Some(r) = rows.next()? {
        #[cfg(test)]
        LOOKED_AT_ROWS_READ.with(|c| c.set(c.get() + 1));
        let wall_ns = r.get::<_, i64>(0)? as u64;
        match spans.last_mut() {
            Some(last) if wall_ns.saturating_sub(last.1) <= join_ns => last.1 = wall_ns,
            _ => spans.push((wall_ns, wall_ns)),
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
    fn db_with_forgets() -> Connection {
        let db = db();
        db.execute_batch(crate::forget::schema()).unwrap();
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

    /// Bug note 2026-12-13T20-27-27: a click anchor rests on the gaze up to 0.5 s before it (and a looked-at click on a
    /// measurement up to 0.2 s after), so a forget takes the anchors whose pre-click look meets its range even when the
    /// click itself fell outside, now and when such a row is written late; anchors whose evidence lies wholly outside
    /// stay, as do guided dots beside the range and every other row past its exclusive end.
    #[test]
    fn a_forget_takes_click_anchors_whose_pre_click_look_meets_it() {
        const MS: u64 = 1_000_000;
        let (from, to) = (10_000 * MS, 20_000 * MS);
        let anchor = |wall_ns: u64, kind: &str| Row::Anchor(Anchor { host_ns: wall_ns, wall_ns, display: Some(1), x: 1., y: 2., kind: kind.into(), held_out: false });
        let rows = || vec![
            anchor(to + 400 * MS, "click"),          // its look began at to - 100 ms: inside
            anchor(to + 450 * MS, "click-unlooked"), // its look began at to - 50 ms: inside
            anchor(to + 500 * MS, "click"),          // its look begins at the exclusive end: outside
            anchor(to + 100 * MS, "dot"),            // a guided dot: its instant only, outside
            anchor(from - 150 * MS, "click"),        // fitted on a measurement up to from + 50 ms: inside
            anchor(from - 150 * MS, "click-unlooked"), // rests only on its look before: outside
            anchor(from - 300 * MS, "click"),        // its evidence ends at from - 100 ms: outside
            Row::Sample(sample(to, 0.5, 0.5)),         // the exclusive end itself: outside
            Row::Sample(sample(to - 1, 0.5, 0.5)),     // inside
        ];
        let kinds = |db: &Connection| -> Vec<(u64, String)> { anchors(db, 0, u64::MAX >> 1).unwrap().into_iter().map(|a| (a.wall_ns, a.kind)).collect() };
        let kept = vec![
            (from - 300 * MS, "click".to_string()),
            (from - 150 * MS, "click-unlooked".to_string()),
            (to + 100 * MS, "dot".to_string()),
            (to + 500 * MS, "click".to_string()),
        ];
        // A forget of rows already written.
        let db = db();
        let run = begin_run(&db, "vision", "1", "clicks", false, None).unwrap();
        insert(&db, Some(1), run, &rows()).unwrap();
        let removed = forget(&db, from, to).unwrap();
        let rows_of = |t: &str| removed.iter().find(|r| r.0 == t).map_or(0, |r| r.1);
        assert_eq!((rows_of("gaze_anchors"), rows_of("gaze_samples")), (3, 1));
        assert_eq!(kinds(&db), kept);
        assert_eq!(samples(&db, 0, u64::MAX >> 1).unwrap().len(), 1, "the sample at the exclusive end stays");
        // The same rows written after the forget committed (the recorder batches them): dropped by the same rule.
        let late = db_with_forgets();
        late.execute("INSERT INTO forgotten_ranges(start_wall_ns,end_wall_ns,kinds,asked_by,asked_wall_ns,counts) VALUES(?1,?2,'[\"screen\"]','test',0,'{}')", params![from as i64, to as i64]).unwrap();
        let run = begin_run(&late, "vision", "1", "clicks", false, None).unwrap();
        insert(&late, Some(1), run, &rows()).unwrap();
        assert_eq!(kinds(&late), kept);
        assert_eq!(samples(&late, 0, u64::MAX >> 1).unwrap().len(), 1);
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
    fn training_copy_and_forget_take_the_same_exclusive_lock() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(TRAINING_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        let guard = training_lock(root.path()).unwrap();
        let second = std::fs::File::open(dir).unwrap();
        assert!(second.try_lock().is_err());
        drop(guard);
        second.try_lock().unwrap();
    }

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
        assert!(forget_training(root.path(),120,500,false).is_err());
        assert!(forget_training(root.path(),120,500,true).is_err());
        assert!(dir.join("early").exists() && dir.join("broken").exists());
        run("broken",Some([150,190]));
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

    /// Review 13 Dec 2026, item 1: a run's copy starts at the keyframe before its window and a click keeps the half
    /// second of measurements before it, so a forget judges each by what it really holds. Synthetic files only.
    #[test]
    fn a_forget_takes_copies_whose_real_frames_or_measurements_reach_into_its_range() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(TRAINING_DIR);
        let run = |name: &str, wall: [u64; 2], host: [u64; 2], frames: &[u64], samples: &[u64]| {
            let d = dir.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("camera.hevc"), b"MARKER-FRAME").unwrap();
            std::fs::write(d.join("dots.json"), serde_json::json!({"run": name, "wall_from": wall[0], "wall_to": wall[1], "host_from": host[0], "host_to": host[1]}).to_string()).unwrap();
            std::fs::write(d.join("host_ns.json"), serde_json::to_vec(frames).unwrap()).unwrap();
            let lines: String = samples.iter().map(|w| format!("{{\"host_ns\":0,\"wall_ns\":{w},\"measurement\":\"00\"}}\n")).collect();
            std::fs::write(d.join("samples.jsonl"), lines).unwrap();
            format!("{{\"run\":\"{name}\"}}\n")
        };
        // Window 600..700; its keyframe copy starts 150 ns of host time earlier, at wall 450.
        let keyframe = run("keyframe", [600, 700], [10_600, 10_700], &[10_450, 10_600, 10_690], &[650]);
        // Window 600..700; a stored measurement at wall 480 (inside the copy, before the planned window).
        let sample = run("sample", [600, 700], [20_600, 20_700], &[20_600], &[480, 650]);
        // Clear of the range on every count.
        let clear = run("clear", [600, 700], [30_600, 30_700], &[30_550], &[620]);
        // Unreadable timing must stop the cut until repaired.
        let garbled = run("garbled", [600, 700], [40_600, 40_700], &[], &[]);
        std::fs::write(dir.join("garbled").join("host_ns.json"), "not json").unwrap();
        std::fs::write(root.path().join(TRAINING_MANIFEST), keyframe + &sample + &clear + &garbled).unwrap();
        // A click at wall 520 keeps measurements from host 5400, 120 before its host 5520: wall 400..520.
        let clicks = [
            serde_json::json!({"host_ns": 5520, "wall_ns": 520, "frames": [{"host_ns": 5400, "measurement": "00"}, {"host_ns": 5510, "measurement": "00"}]}),
            serde_json::json!({"host_ns": 9900, "wall_ns": 900, "frames": [{"host_ns": 9600, "measurement": "00"}]}),
        ];
        std::fs::write(root.path().join(TRAINING_CLICKS), clicks.iter().map(|c| c.to_string() + "\n").collect::<String>()).unwrap();
        assert_eq!(training_run_span(&dir.join("keyframe")), Some([450, 700]));
        assert_eq!(training_run_span(&dir.join("sample")), Some([480, 700]));
        assert_eq!(training_run_span(&dir.join("garbled")), None);
        assert!(validate_training_times(root.path()).is_err());
        assert_eq!(click_span(&clicks[0]), Some([400, 520]));
        assert!(forget_training(root.path(), 400, 500, true).is_err());
        assert!(dir.join("keyframe").exists() && dir.join("garbled").exists());
        std::fs::write(dir.join("garbled").join("host_ns.json"), "[40430]").unwrap();
        forget_training(root.path(), 400, 500, true).unwrap();
        for gone in ["keyframe", "sample", "garbled"] {
            assert!(!dir.join(gone).exists(), "{gone} holds frames or measurements from the forgotten time");
        }
        assert!(dir.join("clear").join("camera.hevc").exists(), "a copy outside the range stays");
        let manifest = std::fs::read_to_string(root.path().join(TRAINING_MANIFEST)).unwrap();
        assert_eq!(manifest, "{\"run\":\"clear\"}\n");
        let left = std::fs::read_to_string(root.path().join(TRAINING_CLICKS)).unwrap();
        assert!(!left.contains("\"wall_ns\":520") && left.contains("\"wall_ns\":900"), "{left}");
        // Nothing of the forgotten time is left in any file of the training store.
        for e in walkdir(&dir) {
            let text = String::from_utf8_lossy(&std::fs::read(&e).unwrap()).into_owned();
            assert!(!text.contains("\"wall_ns\":480") && !text.contains("\"wall_ns\":520"), "{}", e.display());
        }
    }

    fn walkdir(d: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = vec![];
        for e in std::fs::read_dir(d).unwrap().flatten() {
            if e.path().is_dir() { out.extend(walkdir(&e.path())) } else { out.push(e.path()) }
        }
        out
    }

    /// A forget with the camera off reaches each gaze model's own calibrations (`by_model`) in the file too.
    #[test]
    fn interrupted_camera_copy_is_scoped_before_dots_exist() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(TRAINING_DIR);
        for (run, span) in [("near", "[130,200]"), ("far", "[301,400]")] {
            let path = dir.join(run);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("writing-span.json"), span).unwrap();
            std::fs::write(path.join("camera.hevc"), "SYNTHETIC").unwrap();
        }
        std::fs::create_dir(dir.join("empty")).unwrap();
        let staging = root.path().join(TRAINING_MANIFEST).with_extension("jsonl.writing");
        std::fs::write(&staging, "SYNTHETIC").unwrap();
        assert_eq!(forget_training(root.path(),100,300,false).unwrap().0, 1);
        assert!(staging.exists());
        assert_eq!(forget_training(root.path(),100,300,true).unwrap().0, 1);
        assert!(!staging.exists());
        assert!(!dir.join("near").exists());
        assert_eq!(std::fs::read(dir.join("far/camera.hevc")).unwrap(), b"SYNTHETIC");
        assert!(dir.join("empty").is_dir());
    }

    #[test]
    fn legacy_joined_clicks_require_complete_dated_records() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path();
        std::fs::create_dir_all(data.join(TRAINING_DIR))?;
        let path = data.join(TRAINING_CLICKS);
        let hit = r#"{"wall_ns":210,"host_ns":310,"frames":[{"host_ns":299}]}"#;
        let keep = r#"{"wall_ns":200, "x":1.00}"#;
        let torn = format!("{keep}{hit}{{");
        let original = format!("{hit}{keep}\r\n{keep}{hit}\n{torn}");
        std::fs::write(&path, &original)?;
        let dry = clean_training(data, 100, 200, false, false)?;
        assert_eq!(dry, (2, 2 * hit.len() as u64, 1));
        assert!(forget_training_range(data, 100, 200).is_err());
        assert_eq!(std::fs::read_to_string(&path)?, original);
        assert_eq!(clean_training(data, 100, 200, true, false)?, dry);
        assert_eq!(std::fs::read_to_string(&path)?, format!("{keep}\r\n{keep}\n{torn}"));
        assert_eq!(clean_training(data, 100, 200, true, false)?, (0, 0, 1));
        std::fs::write(&path, format!("{keep}{hit}"))?;
        assert_eq!(forget_training_range(data, 100, 200)?.0, 1);
        assert_eq!(std::fs::read_to_string(path)?, keep);
        Ok(())
    }

    #[test]
    fn legacy_manifest_dates_survive_name_reuse_and_damaged_folders() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path();
        let dir = data.join(TRAINING_DIR);
        for (name, dots) in [
            ("broken", "{"),
            ("copy", r#"{"wall_from":300,"wall_to":350,"camera_wall_span":[150,350]}"#),
        ] {
            std::fs::create_dir_all(dir.join(name))?;
            std::fs::write(dir.join(name).join("dots.json"), dots)?;
        }
        let path = data.join(TRAINING_MANIFEST);
        let left = r#"{"run":"copy","wall_from":500,"wall_to":600}"#;
        let hit = r#"{"run":"broken","wall_from":120,"wall_to":150}
{"run":"copy","wall_from":300,"wall_to":350}
"#;
        let original = format!("{hit}{left}");
        std::fs::write(&path, &original)?;
        let dry = clean_training(data, 100, 200, false, false)?;
        assert_eq!((dry.0, dry.2), (1, 1));
        assert_eq!(std::fs::read_to_string(&path)?, original);
        assert_eq!(clean_training(data, 100, 200, true, false)?, dry);
        assert_eq!(std::fs::read_to_string(path)?, left);
        assert_eq!(std::fs::read_to_string(dir.join("broken/dots.json"))?, "{");
        assert!(!dir.join("copy").exists());
        assert_eq!(clean_training(data, 100, 200, true, false)?, (0, 0, 1));
        Ok(())
    }

    /// Review 14 Dec: a run forgotten while it waited is removed by the recorder's tolerant cleanup even beside a torn
    /// click, an orphan folder, an orphan manifest row and a linked staging path; nothing unknown is touched, the link
    /// is never followed, the dated manifest row it blocks fails the pass as a blocked rewrite (not an untimed record)
    /// until the path is restored, the next pass then removes it, and the strict path still refuses before any change.
    #[cfg(unix)]
    #[test]
    fn tolerant_cleanup_removes_a_delayed_run_beside_unknown_records() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path();
        let dir = data.join(TRAINING_DIR);
        let delayed = dir.join("delayed");
        std::fs::create_dir_all(&delayed)?;
        std::fs::write(delayed.join("dots.json"), r#"{"wall_from":140,"wall_to":160}"#)?;
        std::fs::create_dir_all(dir.join("orphan"))?;
        std::fs::write(dir.join("orphan/frames.mp4"), b"x")?;
        let later = dir.join("later");
        std::fs::create_dir_all(&later)?;
        std::fs::write(later.join("dots.json"), r#"{"wall_from":500,"wall_to":600}"#)?;
        let manifest = data.join(TRAINING_MANIFEST);
        let orphan_row = "{\"run\":\"gone\"}\n";
        let later_row = "{\"run\":\"later\",\"wall_from\":500,\"wall_to\":600}\n";
        std::fs::write(&manifest, format!("{{\"run\":\"delayed\",\"wall_from\":140,\"wall_to\":160}}\n{orphan_row}{later_row}"))?;
        let clicks = data.join(TRAINING_CLICKS);
        let torn = "{\"wall_ns\":150,\"fra\n";
        let kept = "{\"wall_ns\":700}\n";
        std::fs::write(&clicks, format!("{torn}{{\"wall_ns\":150}}\n{kept}"))?;
        let outside = data.join("unrelated");
        std::fs::write(&outside, b"not gaze")?;
        let staging = manifest.with_extension("jsonl.forget");
        std::os::unix::fs::symlink(&outside, &staging)?;
        let before = std::fs::read(&manifest)?;
        assert!(forget_training_range(data, 100, 200).is_err(), "strict clients still refuse");
        assert!(delayed.is_dir());
        assert_eq!(std::fs::read(&manifest)?, before);

        let err = forget_known_training_range(data, 100, 200).unwrap_err();
        let blocked = err.downcast_ref::<BlockedRewrite>().expect("a blocked rewrite is its own failure");
        assert_eq!((blocked.paths.as_slice(), blocked.records), (std::slice::from_ref(&manifest), 1), "the dated row is not called untimed");
        assert!(!delayed.exists(), "independent known copies go first");
        assert!(later.is_dir() && dir.join("orphan/frames.mp4").is_file());
        assert_eq!(std::fs::read_to_string(&clicks)?, format!("{torn}{kept}"));
        assert_eq!(std::fs::read(&manifest)?, before, "a blocked staging path holds back only its own file");
        assert_eq!(std::fs::read(&outside)?, b"not gaze");
        assert!(staging.is_symlink());

        let repeat = forget_known_training_range(data, 100, 200).unwrap_err();
        assert!(repeat.downcast_ref::<BlockedRewrite>().is_some(), "a retry stays blocked until the path is restored");
        assert_eq!(std::fs::read(&manifest)?, before);
        assert_eq!(std::fs::read_to_string(&clicks)?, format!("{torn}{kept}"));
        std::fs::remove_file(&staging)?;
        let (rows, _, unknown) = forget_known_training_range(data, 100, 200)?;
        assert_eq!(rows, 0, "manifest rows are not counted as runs");
        assert!(unknown >= 2, "torn click and orphans are still reported: {unknown}");
        assert_eq!(std::fs::read_to_string(&manifest)?, format!("{orphan_row}{later_row}"));
        let settled = forget_known_training_range(data, 100, 200)?;
        assert_eq!((settled.0, settled.1), (0, 0));
        assert_eq!(std::fs::read_to_string(&clicks)?, format!("{torn}{kept}"));
        Ok(())
    }

    /// Review 14 Dec: a folder at the click file's staging path blocks only that rewrite. The dated click stays and
    /// the pass fails as a blocked rewrite each time; once the path is restored the next pass removes it.
    #[test]
    fn a_folder_at_the_staging_path_blocks_until_restored() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path();
        std::fs::create_dir_all(data.join(TRAINING_DIR))?;
        let clicks = data.join(TRAINING_CLICKS);
        let kept = "{\"wall_ns\":700}\n";
        std::fs::write(&clicks, format!("{{\"wall_ns\":150}}\n{kept}"))?;
        let staging = clicks.with_extension("jsonl.forget");
        std::fs::create_dir(&staging)?;
        std::fs::write(staging.join("inside"), b"x")?;
        assert!(forget_training_range(data, 100, 200).is_err(), "strict clients still refuse");
        for _ in 0..2 {
            let err = clean_training(data, 100, 200, true, false).unwrap_err();
            let blocked = err.downcast_ref::<BlockedRewrite>().expect("blocked rewrite");
            assert_eq!(blocked.records, 1);
            assert_eq!(std::fs::read_to_string(&clicks)?, format!("{{\"wall_ns\":150}}\n{kept}"));
            assert!(staging.join("inside").is_file());
        }
        std::fs::remove_file(staging.join("inside"))?;
        std::fs::remove_dir(&staging)?;
        assert_eq!(forget_known_training_range(data, 100, 200)?.0, 1);
        assert_eq!(std::fs::read_to_string(&clicks)?, kept);
        assert_eq!(forget_known_training_range(data, 100, 200)?, (0, 0, 0));
        Ok(())
    }

    #[test]
    fn strict_orphan_refusal_precedes_every_training_mutation() -> Result<()> {
        let root = tempfile::tempdir()?;
        let data = root.path();
        let run = data.join(TRAINING_DIR).join("known");
        std::fs::create_dir_all(&run)?;
        std::fs::write(run.join("dots.json"), r#"{"wall_from":125,"wall_to":160}"#)?;
        let manifest = data.join(TRAINING_MANIFEST);
        let clicks = data.join(TRAINING_CLICKS);
        let stale = clicks.with_extension("jsonl.forget");
        let records = b"{\"run\":\"known\"}\n{\"run\":\"missing\"}\n";
        std::fs::write(&manifest, records)?;
        std::fs::write(&clicks, b"{\"wall_ns\":150}\n")?;
        std::fs::write(&stale, b"staged")?;
        assert!(forget_training_range(data, 100, 200).is_err());
        assert_eq!(std::fs::read(manifest)?, records);
        assert_eq!(std::fs::read(clicks)?, b"{\"wall_ns\":150}\n");
        assert_eq!(std::fs::read(stale)?, b"staged");
        assert!(run.is_dir());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn linked_click_file_is_never_followed_or_declared_clean() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        std::fs::create_dir_all(data.join(TRAINING_DIR)).unwrap();
        let other = data.join("unrelated");
        let marker = b"{\"wall_ns\":150}\n";
        std::fs::write(&other, marker).unwrap();
        std::os::unix::fs::symlink(&other, data.join(TRAINING_CLICKS)).unwrap();
        assert!(forget_training(data, 100, 200, true).is_err());
        assert_eq!(clean_training(data, 100, 200, true, false).unwrap(), (0, 0, 1));
        assert_eq!(std::fs::read(other).unwrap(), marker);
        assert!(data.join(TRAINING_CLICKS).is_symlink());
    }

    #[test]
    fn untimed_calibration_never_causes_an_unrelated_delete() {
        let root=tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("gaze")).unwrap();
        let file=root.path().join(CALIBRATION_FILE);
        for bytes in [r#"{"displays":{"old":{"readout":{"wall_ns":500}}}}"#,"garbled"] {
            std::fs::write(&file,bytes).unwrap();
            let result = forget_calibrations(root.path(),100,200,true);
            if bytes == "garbled" { assert!(result.is_err()); } else { assert_eq!(result.unwrap(), (0, 1)); }
            assert_eq!(std::fs::read_to_string(&file).unwrap(),bytes);
        }
    }
    #[test]
    fn a_forget_removes_the_per_model_calibrations_in_its_range() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("gaze")).unwrap();
        let file = serde_json::json!({
            "displays": { "a": { "taken_wall_ns": [100, 200] } },
            "by_model": { "m\u{1f}a": { "taken_wall_ns": [150, 250] }, "m\u{1f}b": { "taken_wall_ns": [1000, 1100] } }
        });
        std::fs::write(root.path().join(CALIBRATION_FILE), serde_json::to_vec(&file).unwrap()).unwrap();
        assert_eq!(forget_calibrations(root.path(), 120, 500, true).unwrap(), (2, 0));
        let left: serde_json::Value = serde_json::from_slice(&std::fs::read(root.path().join(CALIBRATION_FILE)).unwrap()).unwrap();
        assert!(left["displays"].as_object().unwrap().is_empty());
        assert_eq!(left["by_model"].as_object().unwrap().keys().collect::<Vec<_>>(), vec!["m\u{1f}b"]);
    }

    #[test]
    fn dwell_and_looked_at_stream_without_decoding_measurements_and_cache_display_frames() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(schema())?;
        db.execute_batch(crate::input::schema())?;
        let superseded = begin_run(&db, "old", "1", "c", false, None)?;
        let active = begin_run(&db, "new", "2", "c", true, Some(superseded))?;
        let w1 = crate::input::Window {
            app: Some("com.apple.Safari".into()),
            window_id: Some(1),
            title: "Docs".into(),
            frame: Some([0., 0., 1000., 800.]),
        };
        let w2 = crate::input::Window {
            app: Some("com.apple.Terminal".into()),
            window_id: Some(2),
            title: "Shell".into(),
            frame: Some([1000., 0., 1000., 800.]),
        };
        crate::input::insert(
            &db,
            Some(1),
            &[
                crate::input::Record { host_ns: 10, wall_ns: 100_000_000, event: crate::input::Event::Window { window: w1.clone() } },
                crate::input::Record { host_ns: 500, wall_ns: 100_000_000 + 1000 * 100_000_000, event: crate::input::Event::Window { window: w2.clone() } },
            ],
        )?;
        let mut rows = Vec::with_capacity(2005);
        // Superseded rows must be excluded identically by both baseline and optimized queries.
        for i in 0..5u64 {
            let mut s = sample(100_000_000 + i * 50_000_000, 0.1, 0.1);
            s.display = Some(1);
            rows.push(Row::Sample(s));
        }
        insert(&db, Some(1), superseded, &rows)?;
        rows.clear();
        for i in 0..2000u64 {
            let wall = 100_000_000 + i * 100_000_000;
            let mut s = if i < 20 {
                sample(wall, 0.15, 0.15)
            } else if i % 50 == 0 {
                // Include NULL-point samples to verify 1-row lookahead matches samples[i+1] duration exactly.
                let mut blank = sample(wall, 0.5, 0.5);
                blank.point = None;
                blank
            } else {
                sample(wall, 0.7, 0.7)
            };
            s.display = Some(if i < 1000 { 1 } else { 2 });
            rows.push(Row::Sample(s));
        }
        insert(&db, Some(1), active, &rows)?;

        let from = 100_000_000;
        let to = 100_000_000 + 2000 * 100_000_000;
        let frame_for = |d: u32| match d {
            1 => Some([0., 0., 1000., 800.]),
            2 => Some([1000., 0., 1000., 800.]),
            _ => None,
        };
        // Baseline reference over materialized `samples()`.
        let all = samples(&db, from, to)?;
        assert_eq!(all.len(), 2000, "superseded run excluded");
        let base_looked: Vec<(u64, u64)> = {
            let mut spans: Vec<(u64, u64)> = vec![];
            for s in &all {
                let (Some(d), Some([x, y])) = (s.display, s.point) else { continue };
                if d != 1 || !(0.1..0.2).contains(&x) || !(0.1..0.2).contains(&y) {
                    continue;
                }
                match spans.last_mut() {
                    Some(last) if s.wall_ns.saturating_sub(last.1) <= 200_000_000 => last.1 = s.wall_ns,
                    _ => spans.push((s.wall_ns, s.wall_ns)),
                }
            }
            spans
        };
        LOOKED_AT_ROWS_READ.with(|c| c.set(0));
        let opt_looked = looked_at(&db, from, to, 1, [0.1, 0.1, 0.1, 0.1], 200_000_000)?;
        let opt_rows = LOOKED_AT_ROWS_READ.with(|c| c.replace(0));
        assert_eq!(opt_looked, base_looked, "looked_at exact parity");
        assert_eq!(opt_rows, 20, "100x fewer rows read (20 vs 2000) and zero measurement BLOB decodes");

        // Dwell: display_frame_pt is cached per display (2 calls vs ~1,960 calls baseline) with exact parity.
        let frame_calls = std::cell::Cell::new(0usize);
        let opt_dwell = dwell(&db, from, to, "", |d| {
            frame_calls.set(frame_calls.get() + 1);
            frame_for(d)
        })?;
        assert_eq!(frame_calls.get(), 2, "display_frame_pt invoked once per distinct display (~980x fewer calls)");
        assert_eq!(opt_dwell.len(), 2);
        let filtered_dwell = dwell(&db, from, to, "safari", frame_for)?;
        assert_eq!(filtered_dwell.len(), 1);
        assert_eq!(filtered_dwell[0].title, "Docs");
        assert!((filtered_dwell[0].seconds - opt_dwell.iter().find(|d| d.title == "Docs").unwrap().seconds).abs() < 1e-12);
        Ok(())
    }
}
