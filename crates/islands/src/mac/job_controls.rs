//! Native circular header controls for a job island (Stop and Pause/Play).
//!
//! Persistent Core Animation layers that give immediate tactile press feedback, hover highlight,
//! keyboard focus rings, a truthful Stopping spinner (or static ring under Reduce Motion),
//! settled Stopped styling, and a recoverable Failed/retry state.

use objc2::rc::Retained;
use objc2::Message;
use objc2_app_kit::NSColor;
use objc2_core_foundation::CGPoint;
use objc2_foundation::NSArray;
use objc2_quartz_core::{CALayer, CAMediaTiming, CAShapeLayer};

use super::draw;
use super::look::*;
use crate::model::geometry::{Point, Rect};
use crate::model::job_control::{ControlKind, StopPhase};

pub const BUTTON_SIZE: f64 = 24.0;
pub const STOP_DX: f64 = 30.0;
pub const TOGGLE_DX: f64 = 58.0;
pub const HIT_INSET: f64 = -2.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisualState {
    pub expanded: bool,
    pub stop_phase: StopPhase,
    pub held: bool,
    pub hovered: Option<ControlKind>,
    pub pressed: Option<ControlKind>,
    pub focused: Option<ControlKind>,
    pub reduce_motion: bool,
}

pub struct JobControls {
    stop_root: Retained<CALayer>,
    stop_bg: Retained<CALayer>,
    stop_focus: Retained<CALayer>,
    stop_ring: Retained<CAShapeLayer>,
    stop_glyph: Retained<CALayer>,

    toggle_root: Retained<CALayer>,
    toggle_bg: Retained<CALayer>,
    toggle_focus: Retained<CALayer>,
    toggle_glyph: Retained<CALayer>,

    scale: f64,
    last: Option<VisualState>,
}

fn make_ring(size: f64) -> Retained<CAShapeLayer> {
    let r = size / 2.0 - 1.5;
    let c = size / 2.0;
    let path = draw::CgPath::new();
    path.move_to(c, c - r);
    path.arc(c, c, r, -std::f64::consts::FRAC_PI_2, 1.5 * std::f64::consts::PI, false);
    let ring = CAShapeLayer::new();
    no_implicit(&ring);
    ring.setPath(Some(path.cg()));
    ring.setLineWidth(2.0);
    // SAFETY: framework constant.
    ring.setLineCap(unsafe { objc2_quartz_core::kCALineCapRound });
    ring.setFillColor(None);
    ring.setBounds(cgr(Rect::new(0.0, 0.0, size, size)));
    ring.setPosition(pt(c, c));
    ring.setOpacity(0.0);
    ring
}

fn make_focus_ring(size: f64) -> Retained<CALayer> {
    let outer = size + 4.0;
    let l = layer();
    l.setBounds(cgr(Rect::new(0.0, 0.0, outer, outer)));
    l.setPosition(pt(size / 2.0, size / 2.0));
    l.setCornerRadius(outer / 2.0);
    circular(&l);
    l.setBorderWidth(2.0);
    l.setBorderColor(Some(&cg(&blue())));
    l.setOpacity(0.0);
    l
}

fn make_button_shell(size: f64) -> (Retained<CALayer>, Retained<CALayer>, Retained<CALayer>) {
    let root = layer();
    root.setBounds(cgr(Rect::new(0.0, 0.0, size, size)));
    root.setOpacity(0.0);

    let bg = layer();
    bg.setBounds(cgr(Rect::new(0.0, 0.0, size, size)));
    bg.setPosition(pt(size / 2.0, size / 2.0));
    bg.setCornerRadius(size / 2.0);
    circular(&bg);
    root.addSublayer(&bg);

    let focus = make_focus_ring(size);
    root.addSublayer(&focus);

    (root, bg, focus)
}

fn replace_glyph(root: &CALayer, slot: &mut Retained<CALayer>, name: &str, size: f64, color: &NSColor, opacity: f32, scale: f64) {
    slot.removeFromSuperlayer();
    let g = sym(name, size, &[color.retain()], scale);
    quiet(|| {
        g.setPosition(pt(BUTTON_SIZE / 2.0, BUTTON_SIZE / 2.0));
        g.setOpacity(opacity);
    });
    root.addSublayer(&g);
    *slot = g;
}

impl JobControls {
    pub fn new(parent: &CALayer, scale: f64) -> Self {
        let (stop_root, stop_bg, stop_focus) = make_button_shell(BUTTON_SIZE);
        let stop_ring = make_ring(BUTTON_SIZE);
        stop_root.addSublayer(&stop_ring);
        let stop_glyph = sym("stop.fill", 10.5, &[red()], scale);
        quiet(|| stop_glyph.setPosition(pt(BUTTON_SIZE / 2.0, BUTTON_SIZE / 2.0)));
        stop_root.addSublayer(&stop_glyph);

        let (toggle_root, toggle_bg, toggle_focus) = make_button_shell(BUTTON_SIZE);
        let toggle_glyph = sym("pause.fill", 11.5, &[white(0.92)], scale);
        quiet(|| toggle_glyph.setPosition(pt(BUTTON_SIZE / 2.0, BUTTON_SIZE / 2.0)));
        toggle_root.addSublayer(&toggle_glyph);

        parent.addSublayer(&stop_root);
        parent.addSublayer(&toggle_root);

        Self {
            stop_root,
            stop_bg,
            stop_focus,
            stop_ring,
            stop_glyph,
            toggle_root,
            toggle_bg,
            toggle_focus,
            toggle_glyph,
            scale,
            last: None,
        }
    }

    pub fn detach(&self) {
        self.stop_ring.remove_anim("stopSpin");
        self.stop_root.removeAllAnimations();
        self.toggle_root.removeAllAnimations();
        self.stop_root.removeFromSuperlayer();
        self.toggle_root.removeFromSuperlayer();
    }

    pub fn hit(&self, shape_origin: CGPoint, view_point: CGPoint) -> Option<ControlKind> {
        let p = Point::new(view_point.x, view_point.y);
        for (kind, layer) in [(ControlKind::Stop, &self.stop_root), (ControlKind::Toggle, &self.toggle_root)] {
            if layer.opacity() <= 0.01 {
                continue;
            }
            let r = rect_of(layer.frame()).inset(HIT_INSET, HIT_INSET).offset(shape_origin.x, shape_origin.y);
            if r.contains(p) {
                return Some(kind);
            }
        }
        None
    }

    pub fn center_in_view(&self, shape_origin: CGPoint, kind: ControlKind) -> CGPoint {
        let layer = match kind {
            ControlKind::Stop => &self.stop_root,
            ControlKind::Toggle => &self.toggle_root,
        };
        let pos = layer.position();
        pt(shape_origin.x + pos.x, shape_origin.y + pos.y)
    }

    /// Subtle tactile acknowledgement when Stop is clicked again while already Stopping.
    pub fn pulse_pending(&self, reduce_motion: bool) {
        if reduce_motion {
            let a = basic("opacity", Some(any(&*num(0.55))), Some(any(&*num(1.0))), 0.16);
            a.setTimingFunction(Some(&ease_out()));
            add(&self.stop_bg, &a, "pendingAck");
        } else {
            let s = keyframes("transform.scale", &[1.0, 0.90, 1.03, 1.0], Some(&[0.0, 0.28, 0.72, 1.0]), 0.24);
            s.setTimingFunction(Some(&ease_out()));
            add(&self.stop_root, &s, "pendingAck");
            let b = basic("opacity", Some(any(&*num(0.62))), Some(any(&*num(1.0))), 0.20);
            b.setTimingFunction(Some(&ease_out()));
            add(&self.stop_bg, &b, "pendingAckOp");
        }
    }

    /// Brief visible press feedback for keyboard activation (`Space`, `Return`, or `⌘.`).
    pub fn flash_keyboard_press(&self, kind: ControlKind, reduce_motion: bool) {
        let root = match kind {
            ControlKind::Stop => &self.stop_root,
            ControlKind::Toggle => &self.toggle_root,
        };
        let bg = match kind {
            ControlKind::Stop => &self.stop_bg,
            ControlKind::Toggle => &self.toggle_bg,
        };
        if reduce_motion {
            let a = basic("opacity", Some(any(&*num(0.5))), Some(any(&*num(1.0))), 0.14);
            a.setTimingFunction(Some(&ease_out()));
            add(bg, &a, "keyPress");
        } else {
            let s = keyframes("transform.scale", &[1.0, 0.86, 1.0], Some(&[0.0, 0.35, 1.0]), 0.20);
            s.setTimingFunction(Some(&ease_out()));
            add(root, &s, "keyPress");
        }
    }

    pub fn sync(&mut self, parent: &CALayer, close_center: CGPoint, state: VisualState, animated: bool) {
        quiet(|| {
            if self.stop_root.superlayer().map(|s| Retained::as_ptr(&s)) != Some(parent as *const CALayer) {
                parent.addSublayer(&self.stop_root);
            }
            if self.toggle_root.superlayer().map(|s| Retained::as_ptr(&s)) != Some(parent as *const CALayer) {
                parent.addSublayer(&self.toggle_root);
            }
            self.stop_root.setPosition(pt(close_center.x - STOP_DX, close_center.y));
            self.toggle_root.setPosition(pt(close_center.x - TOGGLE_DX, close_center.y));
        });

        let prev = self.last.clone();
        let prev = prev.as_ref();
        if prev == Some(&state) {
            return;
        }

        let target_op: f32 = if state.expanded { 1.0 } else { 0.0 };
        let exp_changed = prev.is_none_or(|p| p.expanded != state.expanded);
        if exp_changed {
            for l in [&self.stop_root, &self.toggle_root] {
                if animated && !state.reduce_motion {
                    fade(l, target_op, if state.expanded { 0.2 } else { 0.08 }, if state.expanded { 0.15 } else { 0.0 });
                } else {
                    quiet(|| l.setOpacity(target_op));
                }
            }
        }

        self.apply_stop(prev, &state, animated);
        self.apply_toggle(prev, &state, animated);

        self.last = Some(state);
    }

    fn apply_stop(&mut self, prev: Option<&VisualState>, state: &VisualState, animated: bool) {
        let hovered = state.hovered == Some(ControlKind::Stop);
        let pressed = state.pressed == Some(ControlKind::Stop);
        let focused = state.focused == Some(ControlKind::Stop);
        let was_pressed = prev.is_some_and(|p| p.pressed == Some(ControlKind::Stop));
        let phase_changed = prev.is_none_or(|p| p.stop_phase != state.stop_phase);
        let rm_changed = prev.is_none_or(|p| p.reduce_motion != state.reduce_motion);

        quiet(|| {
            self.stop_focus.setOpacity(if focused { 1.0 } else { 0.0 });
        });

        match &state.stop_phase {
            StopPhase::Ready => {
                let (fill, border, bw, glyph_col) = if pressed {
                    (rgb(0xFF453A, 0.54), rgb(0xFF453A, 0.96), 1.35, white(1.0))
                } else if hovered {
                    (rgb(0xFF453A, 0.34), rgb(0xFF453A, 0.55), 1.0, red())
                } else {
                    (rgb(0xFF453A, 0.20), rgb(0xFF453A, 0.30), 1.0, red())
                };
                quiet(|| {
                    set_bg(&self.stop_bg, &fill);
                    self.stop_bg.setBorderColor(Some(&cg(&border)));
                    self.stop_bg.setBorderWidth(bw);
                    self.stop_ring.remove_anim("stopSpin");
                    self.stop_ring.setOpacity(0.0);
                });
                replace_glyph(&self.stop_root, &mut self.stop_glyph, "stop.fill", 10.5, &glyph_col, 1.0, self.scale);
            }
            StopPhase::Stopping { .. } => {
                let fill = if pressed { rgb(0xFF453A, 0.40) } else { rgb(0xFF453A, 0.22) };
                let border = if state.reduce_motion { rgb(0xFF9F0A, 0.90) } else { rgb(0xFF453A, 0.24) };
                quiet(|| {
                    set_bg(&self.stop_bg, &fill);
                    self.stop_bg.setBorderColor(Some(&cg(&border)));
                    self.stop_bg.setBorderWidth(if state.reduce_motion { 1.75 } else { 1.0 });
                    self.stop_ring.setOpacity(1.0);
                    if state.reduce_motion {
                        self.stop_ring.remove_anim("stopSpin");
                        self.stop_ring.setStrokeColor(Some(&cg(&orange())));
                        self.stop_ring.setStrokeStart(0.0);
                        self.stop_ring.setStrokeEnd(1.0);
                        let dash = NSArray::from_retained_slice(&[num(3.5), num(2.5)]);
                        self.stop_ring.setLineDashPattern(Some(&dash));
                    } else {
                        self.stop_ring.setLineDashPattern(None);
                        self.stop_ring.setStrokeColor(Some(&cg(&red())));
                        self.stop_ring.setStrokeStart(0.0);
                        self.stop_ring.setStrokeEnd(0.68);
                    }
                });
                if !state.reduce_motion && (!self.stop_ring.has_anim("stopSpin") || phase_changed || rm_changed) {
                    let spin = basic("transform.rotation.z", Some(any(&*num(0.0))), Some(any(&*num(2.0 * std::f64::consts::PI))), 0.85);
                    spin.setRepeatCount(f32::INFINITY);
                    timed(&spin, &self.stop_ring);
                    add(&self.stop_ring, &spin, "stopSpin");
                }
                replace_glyph(&self.stop_root, &mut self.stop_glyph, "stop.fill", 9.0, &red(), 0.78, self.scale);
            }
            StopPhase::Stopped { .. } => {
                quiet(|| {
                    set_bg(&self.stop_bg, &white(0.08));
                    self.stop_bg.setBorderColor(Some(&cg(&white(0.16))));
                    self.stop_bg.setBorderWidth(1.0);
                    self.stop_ring.remove_anim("stopSpin");
                    self.stop_ring.setOpacity(0.0);
                });
                replace_glyph(&self.stop_root, &mut self.stop_glyph, "stop.fill", 10.0, &white(0.36), 0.85, self.scale);
            }
            StopPhase::Failed { .. } => {
                let (fill, border, bw, glyph_col) = if pressed {
                    (rgb(0xFF453A, 0.60), orange(), 1.85, white(1.0))
                } else if hovered {
                    (rgb(0xFF453A, 0.42), orange(), 1.75, white(1.0))
                } else {
                    (rgb(0xFF453A, 0.30), orange(), 1.75, red())
                };
                quiet(|| {
                    set_bg(&self.stop_bg, &fill);
                    self.stop_bg.setBorderColor(Some(&cg(&border)));
                    self.stop_bg.setBorderWidth(bw);
                    self.stop_ring.remove_anim("stopSpin");
                    self.stop_ring.setOpacity(0.0);
                });
                replace_glyph(&self.stop_root, &mut self.stop_glyph, "stop.fill", 10.5, &glyph_col, 1.0, self.scale);
                if phase_changed && animated && !state.reduce_motion {
                    let shake = keyframes("transform.translation.x", &[0.0, -3.0, 3.0, -1.8, 1.8, 0.0], Some(&[0.0, 0.2, 0.42, 0.64, 0.84, 1.0]), 0.24);
                    shake.setTimingFunction(Some(&ease_out()));
                    add(&self.stop_root, &shake, "stopFailShake");
                }
            }
        }

        // Tactile native press scale (skipped when Reduce Motion is enabled).
        let target_scale = if pressed && !state.reduce_motion && !matches!(state.stop_phase, StopPhase::Stopped { .. }) {
            0.86
        } else if hovered && !state.reduce_motion && matches!(state.stop_phase, StopPhase::Ready | StopPhase::Failed { .. }) {
            1.04
        } else {
            1.0
        };
        if state.reduce_motion {
            quiet(|| {
                self.stop_root.remove_anim("transform.scale");
                self.stop_root.set_key_value("transform.scale", any(&*num(1.0)));
            });
        } else if pressed != was_pressed || prev.is_none_or(|p| p.hovered != state.hovered) || rm_changed {
            if pressed {
                let from = shown(&self.stop_root).key_value("transform.scale");
                self.stop_root.set_key_value("transform.scale", any(&*num(target_scale)));
                let a = basic("transform.scale", from.as_deref(), Some(any(&*num(target_scale))), 0.08);
                a.setTimingFunction(Some(&ease_out()));
                add(&self.stop_root, &a, "transform.scale");
            } else {
                spring_to(&self.stop_root, "transform.scale", any(&*num(target_scale)), Spring { response: 0.22, damping: 0.72 });
            }
        }
    }

    fn apply_toggle(&mut self, prev: Option<&VisualState>, state: &VisualState, animated: bool) {
        let stopping = matches!(state.stop_phase, StopPhase::Stopping { .. });
        let hovered = !stopping && state.hovered == Some(ControlKind::Toggle);
        let pressed = !stopping && state.pressed == Some(ControlKind::Toggle);
        let focused = state.focused == Some(ControlKind::Toggle);
        let was_pressed = prev.is_some_and(|p| p.pressed == Some(ControlKind::Toggle));
        let held_changed = prev.is_none_or(|p| p.held != state.held);
        let rm_changed = prev.is_none_or(|p| p.reduce_motion != state.reduce_motion);

        quiet(|| {
            self.toggle_focus.setOpacity(if focused { 1.0 } else { 0.0 });
        });

        let (fill, border, bw, glyph_op) = if stopping {
            (white(0.08), white(0.12), 1.0, 0.35f32)
        } else if pressed {
            (white(0.36), white(0.60), 1.25, 1.0)
        } else if hovered {
            (white(0.24), white(0.34), 1.0, 1.0)
        } else {
            (white(0.14), white(0.20), 1.0, 0.92)
        };
        quiet(|| {
            set_bg(&self.toggle_bg, &fill);
            self.toggle_bg.setBorderColor(Some(&cg(&border)));
            self.toggle_bg.setBorderWidth(bw);
        });
        let symbol = if state.held { "play.fill" } else { "pause.fill" };
        replace_glyph(&self.toggle_root, &mut self.toggle_glyph, symbol, 11.5, &white(0.95), glyph_op, self.scale);

        if animated && held_changed && state.held && !state.reduce_motion {
            self.toggle_glyph.setOpacity(0.25);
            fade(&self.toggle_glyph, glyph_op, 0.32, 0.0);
        }

        let target_scale = if pressed && !state.reduce_motion {
            0.86
        } else if hovered && !state.reduce_motion {
            1.04
        } else {
            1.0
        };
        if state.reduce_motion {
            quiet(|| {
                self.toggle_root.remove_anim("transform.scale");
                self.toggle_root.set_key_value("transform.scale", any(&*num(1.0)));
            });
        } else if pressed != was_pressed || prev.is_none_or(|p| p.hovered != state.hovered) || rm_changed {
            if pressed {
                let from = shown(&self.toggle_root).key_value("transform.scale");
                self.toggle_root.set_key_value("transform.scale", any(&*num(target_scale)));
                let a = basic("transform.scale", from.as_deref(), Some(any(&*num(target_scale))), 0.08);
                a.setTimingFunction(Some(&ease_out()));
                add(&self.toggle_root, &a, "transform.scale");
            } else {
                spring_to(&self.toggle_root, "transform.scale", any(&*num(target_scale)), Spring { response: 0.22, damping: 0.72 });
            }
        }
    }

    #[cfg(feature = "lab")]
    pub fn debug_summary(&self) -> String {
        let stop_spin = self.stop_ring.has_anim("stopSpin");
        let stop_ring_op = shown(&self.stop_ring).opacity();
        let stop_scale: f64 = shown(&self.stop_root)
            .key_value("transform.scale")
            .map(|v| unsafe { objc2::msg_send![&*v, doubleValue] })
            .unwrap_or(1.0);
        let focus_stop = shown(&self.stop_focus).opacity();
        let focus_toggle = shown(&self.toggle_focus).opacity();
        format!(
            "phase={:?} spin={stop_spin} ring_op={stop_ring_op:.2} stop_scale={stop_scale:.2} focus=({focus_toggle:.1},{focus_stop:.1})",
            self.last.as_ref().map(|l| &l.stop_phase)
        )
    }
}
