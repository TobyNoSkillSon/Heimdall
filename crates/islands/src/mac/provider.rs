//! The provider's mark on a job island (islands redesign, 22 Nov; `lab/islands-redesign/reference.md`): the agent's
//! own logo in a small dark disc, the working arc hugging it while it runs, a dot on it while it waits on the user.
//!
//! The marks are the providers' source assets, never redrawn: `<Resources>/providers/<name>.svg|png` in the bundled
//! helper (the personal editions only, `scripts/bundle_islands.sh`), else `FLOATING_ISLANDS_PROVIDER_ICONS` (lab
//! renders), else, in a lab build, the repository's `assets/personal/providers`. Without a file the neutral mark shows.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use objc2::rc::Retained;
use objc2_app_kit::NSColor;
use objc2_foundation::NSBundle;
use objc2_quartz_core::{CALayer, CAShapeLayer};

use super::draw;
use super::look::*;
use crate::model::geometry::Rect;
use crate::model::provider::Provider;

// The badge's size comes from its caller (`island::JOB_BADGE`); it was bigger than a plain island's icon on the
// two-line header (Toby, 22 Nov 18:54: "bigger") and is now the one-line pill's (night1130 islands-viewer).
const DISC_K: f64 = 0.86;
const MARK_K: f64 = 0.56;
const ARC_W: f64 = 1.8;
/// The status badge (waiting, question, done, failed) on the disc's top right: clearly visible, not a dot.
const BADGE_K: f64 = 0.5;

thread_local! {
    static MARKS: RefCell<HashMap<(&'static str, usize), Option<draw::Image>>> = RefCell::new(HashMap::new());
}

fn folders() -> Vec<PathBuf> {
    let mut out = vec![];
    if let Some(d) = std::env::var_os("FLOATING_ISLANDS_PROVIDER_ICONS").filter(|d| !d.is_empty()) {
        out.push(PathBuf::from(d));
    }
    if let Some(r) = NSBundle::mainBundle().resourcePath() {
        out.push(PathBuf::from(r.to_string()).join("providers"));
    }
    #[cfg(feature = "lab")]
    out.push(PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/personal/providers")));
    out
}

/// The provider's mark drawn at `px` pixels, cached; `None` when no file of it is found.
pub fn mark(p: Provider, px: usize) -> Option<draw::Image> {
    let name = p.asset()?;
    MARKS.with(|m| {
        m.borrow_mut()
            .entry((name, px))
            .or_insert_with(|| {
                folders().into_iter().flat_map(|d| ["svg", "png"].map(|e| d.join(format!("{name}.{e}")))).find(|f| f.is_file()).and_then(|f| draw::image_file_fit(&f, px))
            })
            .clone()
    })
}

/// What the badge shows besides the mark.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Badge {
    /// Running with no count: the arc (a quarter turn long) that turns once every few seconds.
    Spinner,
    /// Running with a measured share: a faint track and the arc to that share.
    Progress(f64),
    /// Waiting on the user: an orange dot; a question: a blue dot.
    Waiting,
    Question,
    /// Over: a small green check or red cross on the disc's corner; the provider's mark stays (climb round 3).
    Done,
    Failed,
    /// Nothing around it.
    Plain,
}

/// The badge layer (`size` square): the disc, the mark, and per `badge` the working arc, or a full ring in the
/// state's colour with a status badge on the corner (amber waiting or asking, green done, red failed: colour carries
/// the state, Toby 22 Nov 18:54). Returns the layer, the arc (spinner or progress ring) and the badge's halo.
pub fn badge(p: Provider, badge: Badge, size: f64, scale: f64) -> (Retained<CALayer>, Option<Retained<CAShapeLayer>>, Option<Retained<CALayer>>) {
    let c = layer();
    c.setBounds(cgr(Rect::new(0.0, 0.0, size, size)));
    let mid = size / 2.0;
    let disc_d = size * DISC_K;
    let mark_d = size * MARK_K;
    let arc_r = disc_d / 2.0 + 1.6;
    let disc = boxed(mid - disc_d / 2.0, mid - disc_d / 2.0, disc_d, disc_d, &white(0.13), disc_d / 2.0);
    c.addSublayer(&disc);
    match mark(p, (mark_d * scale).ceil() as usize) {
        Some(img) => {
            let m = layer();
            m.setFrame(cgr(Rect::new(mid - mark_d / 2.0, mid - mark_d / 2.0, mark_d, mark_d)));
            m.setContentsScale(scale);
            // SAFETY: a framework constant.
            m.setContentsGravity(unsafe { objc2_quartz_core::kCAGravityResizeAspect });
            // SAFETY: a CGImage as layer contents.
            unsafe { m.setContents(Some(img.object())) };
            no_implicit(&m);
            c.addSublayer(&m);
        }
        None => {
            // The neutral mark: a plain sparkle in grey, for providers without a source asset here.
            let s = symbol_layer("sparkle", mark_d * 0.85, &[white(0.78)], Weight::Semibold, scale);
            s.setPosition(pt(mid, mid));
            c.addSublayer(&s);
        }
    }
    let path = draw::CgPath::new();
    path.move_to(mid, mid - arc_r);
    path.arc(mid, mid, arc_r, -std::f64::consts::FRAC_PI_2, 1.5 * std::f64::consts::PI, false);
    let ring = |color: &NSColor| {
        let a = CAShapeLayer::new();
        no_implicit(&a);
        a.setPath(Some(path.cg()));
        a.setLineWidth(ARC_W);
        // SAFETY: a framework constant.
        a.setLineCap(unsafe { objc2_quartz_core::kCALineCapRound });
        a.setStrokeColor(Some(&cg(color)));
        a.setFillColor(None);
        a.setFrame(c.bounds());
        c.addSublayer(&a);
        a
    };
    let mut arc_out = None;
    let mut halo_out = None;
    let status: Option<(&str, Retained<NSColor>)> = match badge {
        Badge::Spinner | Badge::Progress(_) => {
            // A faint full ring under the arc, so the arc reads as part of a ring hugging the disc (climb round 3).
            let _track = ring(&white(if matches!(badge, Badge::Progress(_)) { 0.18 } else { 0.12 }));
            let arc = ring(&white(0.95));
            arc.setStrokeEnd(if let Badge::Progress(v) = badge { v.clamp(0.0, 1.0) } else { 0.28 });
            arc_out = Some(arc);
            None
        }
        Badge::Waiting => Some(("bell.fill", orange())),
        Badge::Question => Some(("questionmark", orange())),
        Badge::Done => Some(("checkmark", green())),
        Badge::Failed => Some(("xmark", red())),
        Badge::Plain => None,
    };
    if let Some((glyph, colour)) = status {
        // The whole ring in the state's colour, and a badge with its glyph on the corner.
        ring(&colour);
        let d = size * BADGE_K;
        let (cx, cy) = (size - d / 2.0 + 2.0, d / 2.0 - 2.0);
        let halo = boxed(cx - d / 2.0, cy - d / 2.0, d, d, &colour, d / 2.0);
        halo.setOpacity(0.0);
        c.addSublayer(&halo);
        // A ring of the island's black keeps the badge apart from the disc.
        c.addSublayer(&boxed(cx - d / 2.0 - 2.0, cy - d / 2.0 - 2.0, d + 4.0, d + 4.0, &black(), d / 2.0 + 2.0));
        c.addSublayer(&boxed(cx - d / 2.0, cy - d / 2.0, d, d, &colour, d / 2.0));
        let g = symbol_layer(glyph, d * 0.56, &[black()], Weight::Bold, scale);
        g.setPosition(pt(cx, cy));
        c.addSublayer(&g);
        if matches!(badge, Badge::Waiting | Badge::Question) {
            halo_out = Some(halo);
        }
    }
    (c, arc_out, halo_out)
}
