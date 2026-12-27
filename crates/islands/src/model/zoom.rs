//! The viewer's zoom (bug note 2026-11-04T19-07-48): pinch, ⌘+ / ⌘− / ⌘0, and fit-to-width when the viewer's width
//! changes, remembered per file. Pure maths and the small JSON memory; the AppKit side is `mac::viewer`.
//!
//! Two numbers: the **zoom** Toby chose (1 = as the viewer first laid the file out, remembered per path) and the
//! **fit** factor, the viewport width over the width the content was first laid out at (1 until the viewer's width
//! changes). What the view shows is `zoom × fit`, so a wider viewer scales its content up instead of reflowing it.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::file::{IslandFile, Paths};
use super::Json;

/// The zoom range for content that can sit smaller than its frame (text, PDF, web pages): half to 8× (Toby, 24 Nov
/// 00:51: pinch "as much as I want"; it was 4×, and WebKit's own pinch stopped a page at 3×).
pub const MIN: f64 = 0.5;
pub const MAX: f64 = 8.0;

/// ⌘+ / ⌘− walk these, as a browser does.
pub const STEPS: [f64; 17] = [0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0];

/// How many files the memory keeps (the least recently zoomed go first).
pub const KEEP: usize = 200;

const EPS: f64 = 0.005;

/// What a zoom keeps within: text, PDF and pages zoom out to half; a picture never goes below its fitted size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Range {
    pub min: f64,
    pub max: f64,
}

impl Range {
    pub const CONTENT: Range = Range { min: MIN, max: MAX };
    pub const PICTURE: Range = Range { min: 1.0, max: MAX };

    /// `z` within the range; anything not a finite positive number is 1.
    pub fn clamp(self, z: f64) -> f64 {
        if !z.is_finite() || z <= 0.0 {
            return 1.0;
        }
        z.clamp(self.min, self.max)
    }
}

/// A zoom key: ⌘= or ⌘+ in, ⌘− out, ⌘0 back to 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    In,
    Out,
    Reset,
}

/// The zoom key for a key-down: `chars` without modifiers (shift still applies), with ⌘ and without ⌃ or ⌥.
pub fn key_for(chars: &str, command: bool, control_or_option: bool) -> Option<Key> {
    if !command || control_or_option {
        return None;
    }
    match chars {
        "=" | "+" => Some(Key::In),
        "-" | "_" | "\u{2212}" => Some(Key::Out),
        "0" => Some(Key::Reset),
        _ => None,
    }
}

/// The next step above `z` (the top of the range at most).
pub fn step_in(z: f64, r: Range) -> f64 {
    let z = r.clamp(z);
    STEPS.iter().copied().find(|s| *s > z + EPS && *s <= r.max + EPS).unwrap_or(r.max)
}

/// The next step below `z` (the bottom of the range at least).
pub fn step_out(z: f64, r: Range) -> f64 {
    let z = r.clamp(z);
    STEPS.iter().rev().copied().find(|s| *s < z - EPS && *s >= r.min - EPS).unwrap_or(r.min)
}

/// The zoom after a key.
pub fn apply(z: f64, key: Key, r: Range) -> f64 {
    match key {
        Key::In => step_in(z, r),
        Key::Out => step_out(z, r),
        Key::Reset => 1.0,
    }
}

/// Fit-to-width: the viewport over the width the content was laid out at (1 when either is unknown).
pub fn fit_width(natural: f64, viewport: f64) -> f64 {
    if !(natural.is_finite() && viewport.is_finite()) || natural <= 0.0 || viewport <= 0.0 {
        return 1.0;
    }
    viewport / natural
}

/// What the view shows: the chosen zoom times the fit.
pub fn effective(zoom: f64, fit: f64) -> f64 {
    zoom * fit
}

/// The chosen zoom back from what the view shows (after a pinch), within the range.
pub fn user_zoom(effective: f64, fit: f64, r: Range) -> f64 {
    if !fit.is_finite() || fit <= 0.0 {
        return r.clamp(effective);
    }
    r.clamp(effective / fit)
}

/// One trackpad magnify event's step (`delta`: NSEvent's magnification, about ±0.01–0.1 a frame): the zoom times
/// `1 + delta`, as AppKit's own scroll views do, within the range. Junk or no change keeps `z`.
pub fn pinch_step(z: f64, delta: f64, r: Range) -> f64 {
    if !delta.is_finite() || !z.is_finite() || z <= 0.0 {
        return z;
    }
    r.clamp(z * (1.0 + delta.max(-0.9)))
}

/// The point to hand WKWebView's `setMagnification:centeredAtPoint:` so the page point under `(x, y)` (view points)
/// stays under it when the magnification changes by `ratio`. WebKit (`WebPage::scalePageInViewCoordinates`) puts the
/// new scroll at `(scroll − point) × ratio`; keeping the point under the fingers wants `(scroll + at) × ratio − at`,
/// so the point is `at × (1/ratio − 1)`. Passing the fingers' point itself zoomed about the page's top-left.
pub fn webkit_center(x: f64, y: f64, ratio: f64) -> (f64, f64) {
    if !ratio.is_finite() || ratio <= 0.0 {
        return (0.0, 0.0);
    }
    let k = 1.0 / ratio - 1.0;
    (x * k, y * k)
}

/// The width text lays out at, in its own points, at magnification `m`: its natural width, or wider when zoomed out
/// so it still fills the viewport (zoomed in, the lines keep their breaks and the view pans, as on a map).
pub fn layout_width(natural: f64, viewport: f64, m: f64) -> f64 {
    if !m.is_finite() || m <= 0.0 {
        return natural;
    }
    natural.max(viewport / m)
}

// MARK: Pictures (bug note 2026-11-10T10-52-07)
//
// A tall picture (a long screenshot, a before/after strip) opens fitted to the viewer's width and scrolls, instead of
// shrunk to the viewer's height; zoom 1 is that fit, zoom below 1 shows more of it, down to the whole picture.

/// The lowest a picture's zoom goes, however tall it is (below this a strip is a sliver).
pub const PICTURE_FLOOR: f64 = 0.1;

/// A picture at zoom 1 in a view `view_w` × `view_h` (points): the document it sits in and the zoom that shows it
/// whole.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PictureFit {
    /// The document: as wide as the view, at least as tall, taller when the picture is.
    pub doc_w: f64,
    pub doc_h: f64,
    /// The picture's width in the document: the view's width, never more than its own points unless the view's
    /// height needs it (a small picture is not blown up; one that fits whole fills as before).
    pub shown_w: f64,
    /// The zoom that shows the whole document (1 when it already fits).
    pub whole: f64,
}

/// Where a picture of `nat_w` × `nat_h` points sits at zoom 1 in a view `view_w` × `view_h`.
pub fn picture_fit(nat_w: f64, nat_h: f64, view_w: f64, view_h: f64) -> PictureFit {
    let ok = |v: f64| v.is_finite() && v > 0.0;
    if !(ok(nat_w) && ok(nat_h) && ok(view_w) && ok(view_h)) {
        return PictureFit { doc_w: view_w.max(0.0), doc_h: view_h.max(0.0), shown_w: view_w.max(0.0), whole: 1.0 };
    }
    let aspect = nat_h / nat_w;
    let shown_w = view_w.min(nat_w.max(view_h / aspect));
    // Within a point of the view (its height was floored to whole points) it fits: no hairline scroll.
    let tall = shown_w * aspect;
    let doc_h = if tall <= view_h + 1.0 { view_h } else { tall };
    PictureFit { doc_w: view_w, doc_h, shown_w, whole: (view_h / doc_h).min(1.0) }
}

/// A picture's zoom range: in to 4×, out to the whole picture (1 when it already fits whole).
pub fn picture_range(whole: f64) -> Range {
    let min = if whole.is_finite() { whole.clamp(PICTURE_FLOOR, 1.0) } else { 1.0 };
    Range { min, max: MAX }
}

// MARK: Pictures past their fit (Toby, 24 Nov 00:27: "zoom in on those islands ... like in the browser")
//
// A big picture (a character sheet) fits the viewer smaller than its own pixels, so 4× its fit was barely 2× its
// pixels. A picture zooms in to 16× its own pixels and at least 16× its fit (`PICTURE_OVER`; Toby, 24 Nov 00:51:
// "as much as I want"), with its 100 % (one picture pixel on one screen pixel) a stop for ⌘+ / ⌘− and the
// double-click.

/// How far past its own pixels, and past its fit, a picture zooms (16×).
pub const PICTURE_OVER: f64 = 16.0;
/// The most a picture's zoom ever reaches, however big the picture is next to its fit.
pub const PICTURE_CEIL: f64 = 512.0;
/// ⌘+ / ⌘− past 8×, for pictures that zoom that far.
pub const HIGH_STEPS: [f64; 13] = [10.0, 12.0, 16.0, 24.0, 32.0, 48.0, 64.0, 96.0, 128.0, 192.0, 256.0, 384.0, 512.0];

/// The zoom at which a picture `px_w` pixels wide, shown `shown_w` points wide at its fit, draws one picture pixel on
/// one screen pixel (`backing`: the display's pixels per point). 1 when anything is unknown.
pub fn picture_native(px_w: f64, backing: f64, shown_w: f64) -> f64 {
    let ok = |v: f64| v.is_finite() && v > 0.0;
    if !(ok(px_w) && ok(backing) && ok(shown_w)) {
        return 1.0;
    }
    (px_w / backing / shown_w).clamp(PICTURE_FLOOR, PICTURE_CEIL)
}

/// A picture's zoom range: out to the whole picture (`whole`), in to 16× its fit or 16× its own pixels, whichever is
/// more (never past `PICTURE_CEIL`).
pub fn picture_range_native(whole: f64, native: f64) -> Range {
    let base = picture_range(whole);
    let native = if native.is_finite() && native > 0.0 { native } else { 1.0 };
    Range { max: (PICTURE_OVER * native).clamp(PICTURE_OVER, PICTURE_CEIL), ..base }
}

/// The stops ⌘+ / ⌘− walk for a picture: the browser steps, the high steps, and its 100 % (`native`).
pub fn picture_steps(native: f64) -> Vec<f64> {
    let mut v: Vec<f64> = STEPS.iter().chain(HIGH_STEPS.iter()).copied().collect();
    if native.is_finite() && native > 0.0 {
        // Its 100 % replaces a step within 10 % of it (no two stops a tap apart).
        v.retain(|s| (s / native - 1.0).abs() > 0.1);
        v.push(native);
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v
}

/// The next stop of `steps` above `z` (the top of the range at most).
pub fn step_in_on(steps: &[f64], z: f64, r: Range) -> f64 {
    let z = r.clamp(z);
    steps.iter().copied().find(|s| *s > z + EPS && *s <= r.max + EPS).unwrap_or(r.max)
}

/// The next stop of `steps` below `z` (the bottom of the range at least).
pub fn step_out_on(steps: &[f64], z: f64, r: Range) -> f64 {
    let z = r.clamp(z);
    steps.iter().rev().copied().find(|s| *s < z - EPS && *s >= r.min - EPS).unwrap_or(r.min)
}

/// The zoom after a key, on `steps`.
pub fn apply_on(steps: &[f64], z: f64, key: Key, r: Range) -> f64 {
    match key {
        Key::In => step_in_on(steps, z, r),
        Key::Out => step_out_on(steps, z, r),
        Key::Reset => 1.0,
    }
}

/// Double-click on a picture whose 100 % is `native`: at its fit, in to its 100 % (2× when that is within a quarter of
/// the fit, as a small picture's is); zoomed either way, back to the fit.
pub fn picture_double_click(z: f64, native: f64) -> f64 {
    if !same(z, 1.0) {
        return 1.0;
    }
    if native.is_finite() && native > 1.25 {
        native
    } else {
        2.0
    }
}

/// Where the view's origin goes when it zooms from `m0` to `m1` about `at` (a point of the view, in the units the
/// origin is in, at `m0`): the document point under `at` stays under it. `origin` and the result are in document
/// points (what a scroll view's clip bounds origin is).
pub fn anchored_origin(origin: (f64, f64), at: (f64, f64), m0: f64, m1: f64) -> (f64, f64) {
    if !(m0.is_finite() && m1.is_finite()) || m0 <= 0.0 || m1 <= 0.0 {
        return origin;
    }
    // The document point under `at`: origin + at / m0. It must be origin' + at / m1.
    let k = 1.0 / m0 - 1.0 / m1;
    (origin.0 + at.0 * k, origin.1 + at.1 * k)
}

/// The content size a picture of `nat_w` × `nat_h` points asks for within `max_w` × `max_h`: its width (never more
/// than its own points), and its height at that width, capped by `max_h` (the rest scrolls).
pub fn picture_content(nat_w: f64, nat_h: f64, max_w: f64, max_h: f64) -> (f64, f64) {
    let k = 1f64.min(max_w / nat_w);
    ((nat_w * k).floor().max(240.0), (nat_h * k).min(max_h).floor().max(60.0))
}

/// The most pixels a picture is loaded at (about 190 MB decoded).
pub const PICTURE_MAX_PIXELS: f64 = 48.0e6;

/// The long side a picture of `w` × `h` pixels is loaded at: its own, so a tall strip fitted to the width (and zoomed
/// in) stays sharp, unless that is more than `PICTURE_MAX_PIXELS`; never under 2400 (the old fixed size).
pub fn picture_load_side(w: f64, h: f64) -> usize {
    if !(w.is_finite() && h.is_finite()) || w <= 0.0 || h <= 0.0 {
        return 2400;
    }
    let s = (PICTURE_MAX_PIXELS / (w * h)).sqrt().min(1.0);
    (w.max(h) * s).floor().max(2400.0) as usize
}

/// ⌘-scroll: the zoom factor for one scroll event's vertical delta (as a browser: away from you zooms in).
/// `precise`: a trackpad's points; else a wheel's lines.
pub fn scroll_factor(dy: f64, precise: bool) -> f64 {
    if !dy.is_finite() {
        return 1.0;
    }
    let k = if precise { 0.006 } else { 0.1 };
    (dy * k).exp().clamp(0.5, 2.0)
}

/// Double-click on a picture: at its fit, in to 2× there; zoomed either way, back to the fit.
pub fn double_click_zoom(z: f64) -> f64 {
    if same(z, 1.0) {
        2.0
    } else {
        1.0
    }
}

/// Whether two zooms are the same for saving (a pinch never lands exactly).
pub fn same(a: f64, b: f64) -> bool {
    (a - b).abs() < EPS
}

/// Per-file zoom memory: `<islands folder>/viewer-zoom.json`, beside `state.json`. Most recently zoomed last.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Memory {
    entries: Vec<(String, f64)>,
}

impl Memory {
    /// The default file (`FLOATING_ISLANDS_DIR` moves it with the rest of the folder).
    pub fn default_path() -> PathBuf {
        Paths::viewer_zoom()
    }

    /// Reads `path`; a missing or broken file is an empty memory.
    pub fn load(path: &Path) -> Memory {
        let Ok(data) = std::fs::read(path) else { return Memory::default() };
        let Ok(Value::Object(o)) = serde_json::from_slice::<Value>(&data) else { return Memory::default() };
        let mut m = Memory::default();
        if let Some(Value::Array(a)) = o.get("files") {
            for e in a {
                let (Some(p), Some(z)) = (e.get("path").and_then(Value::as_str), e.get("zoom").and_then(Value::as_f64)) else { continue };
                if z.is_finite() && z > 0.0 && !p.is_empty() {
                    m.set(p, z);
                }
            }
        }
        m
    }

    /// Writes `path` (atomically, its folder made if missing).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let files: Vec<Value> = self.entries.iter().map(|(p, z)| crate::jobj! {"path": p.clone(), "zoom": (z * 1000.0).round() / 1000.0}.into()).collect();
        let mut o = Json::new();
        o.insert("files".into(), Value::Array(files));
        IslandFile::write_atomic(&o, path)
    }

    /// The zoom remembered for `file` (1 when none).
    pub fn get(&self, file: &str) -> f64 {
        self.entries.iter().find(|(p, _)| p == file).map(|(_, z)| *z).unwrap_or(1.0)
    }

    /// Remember `z` for `file` (1 forgets it); the oldest go past `KEEP`.
    pub fn set(&mut self, file: &str, z: f64) {
        self.entries.retain(|(p, _)| p != file);
        if !same(z, 1.0) {
            self.entries.push((file.to_owned(), z));
        }
        let n = self.entries.len();
        if n > KEEP {
            self.entries.drain(0..n - KEEP);
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The zoom remembered for `file` in the memory at `store`.
pub fn remembered(store: &Path, file: &Path) -> f64 {
    Memory::load(store).get(&file.to_string_lossy())
}

/// Remember `z` for `file` in the memory at `store`; nothing is written when it is already so.
pub fn remember(store: &Path, file: &Path, z: f64) -> std::io::Result<bool> {
    let key = file.to_string_lossy();
    let mut m = Memory::load(store);
    if same(m.get(&key), z) {
        return Ok(false);
    }
    m.set(&key, z);
    m.save(store).map(|_| true)
}
