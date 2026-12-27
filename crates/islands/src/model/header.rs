//! A job card's header: how it moves when the island opens or closes, and its provider mark as a link to the job's
//! thread in T3 Code (bug and request, Toby 23 Nov 22:21).
//!
//! The header used to "hop" on open: fade out, jump, fade back in. Its keyframes were laid out over 1 s inside a 0.3 s
//! group, so the group ended while the header was still invisible and at the pill's place; any update or HTML bitmap
//! landing within that time restarted the hop from invisible. An opened job card showed its body with no header until
//! the updates paused. The header now glides on the shape's spring and is always drawn; the hop is kept for the pill's
//! trailing value, with its keyframes inside its own duration (`Hop`).

use super::geometry::{Point, Rect};
use super::island::{t3_thread_link, Island};

/// A hop's keyframes: out, jump, back in, all within `duration`.
#[derive(Clone, Debug, PartialEq)]
pub struct Hop {
    /// The group's length and every keyframe animation's in it (they must match: a child longer than its group is cut
    /// mid-way, where the layer is invisible).
    pub duration: f64,
    pub child_duration: f64,
    /// Opacity and scale keyframe times (fractions of `child_duration`) and values.
    pub times: Vec<f64>,
    pub opacity: Vec<f64>,
    pub scale: Vec<f64>,
    /// The discrete position switch: keyTimes for [from, to] (three for two values in discrete mode).
    pub jump: Vec<f64>,
}

impl Hop {
    pub fn new(same_place: bool, expanded: bool, from_opacity: f64, target: f64) -> Hop {
        let duration = if expanded { 0.3 } else { 0.26 };
        let (times, opacity, scale) = if same_place {
            (vec![0.0, 1.0], vec![from_opacity, target], vec![1.0, 1.0])
        } else if expanded {
            (vec![0.0, 0.14, 0.36, 1.0], vec![from_opacity, 0.0, 0.0, target], vec![1.0, 0.94, 0.94, 1.0])
        } else {
            (vec![0.0, 0.12, 0.24, 0.7], vec![from_opacity, 0.0, 0.0, target], vec![1.0, 0.94, 0.94, 1.0])
        };
        // The jump happens while it is invisible: between going out and coming back.
        let jump = vec![0.0, if same_place { 0.0 } else { (times[1] + times[2]) / 2.0 }, 1.0];
        Hop { duration, child_duration: duration, times, opacity, scale, jump }
    }

    /// The opacity drawn `t` seconds in (linear between keyframes; held after the last; the model value once the
    /// group is over).
    pub fn opacity_at(&self, t: f64) -> f64 {
        if t >= self.duration {
            return *self.opacity.last().unwrap_or(&1.0);
        }
        let u = (t / self.child_duration).clamp(0.0, 1.0);
        for k in 1..self.times.len() {
            if u <= self.times[k] {
                let (a, b) = (self.times[k - 1], self.times[k]);
                let f = if b > a { (u - a) / (b - a) } else { 1.0 };
                return self.opacity[k - 1] + f * (self.opacity[k] - self.opacity[k - 1]);
            }
        }
        *self.opacity.last().unwrap_or(&1.0)
    }

    /// It comes back in by itself before the group ends (no pop from invisible to drawn when the group is removed).
    pub fn lands_drawn(&self) -> bool {
        let end = *self.opacity.last().unwrap_or(&1.0);
        (self.opacity_at(self.duration - 1e-6) - end).abs() < 1e-3 && self.child_duration <= self.duration + 1e-9
    }
}

/// The link the provider mark opens: the job's thread in T3 Code (`threadLink`, written by Heimdall's binding on
/// every thread-bound job island), else the waiting link (`t3link`); only a `t3code://threads/<env>/<thread>` link.
pub fn thread_link(island: &Island) -> Option<String> {
    ["threadLink", "t3link"]
        .iter()
        .filter_map(|k| island.raw.get(*k).and_then(|v| v.as_str()))
        .find(|l| t3_thread_link(l))
        .map(str::to_owned)
}

/// Where the provider mark is clickable, in shape coordinates: its slot, a little larger than the disc.
pub fn logo_rect(header_x: f64, slot: f64, head_h: f64) -> Rect {
    let pad = 4.0;
    Rect::new(header_x - pad, (head_h - slot) / 2.0 - pad, slot + 2.0 * pad, slot + 2.0 * pad)
}

/// A press at `p` (shape coordinates) opens the thread: only on a job card with a provider mark and a link.
pub fn logo_hit(island: &Island, p: Point, header_x: f64, slot: f64, head_h: f64) -> Option<String> {
    if island.provider().is_none() {
        return None;
    }
    let link = thread_link(island)?;
    logo_rect(header_x, slot, head_h).contains(p).then_some(link)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bug 23 Nov 22:21: the hop's keyframes ran 1 s inside a 0.3 s group, so it ended invisible; every hop now lands
    /// drawn inside its own time.
    #[test]
    fn a_hop_comes_back_in_before_it_ends() {
        for same in [false, true] {
            for expanded in [false, true] {
                for (o0, target) in [(1.0, 1.0), (0.0, 1.0), (1.0, 0.0)] {
                    let h = Hop::new(same, expanded, o0, target);
                    assert!(h.lands_drawn(), "{h:?}");
                    assert!(h.jump[1] <= 1.0 && h.jump.len() == 3);
                    if !same && target == 1.0 {
                        let at_end = h.opacity_at(h.duration * 0.95);
                        assert!(at_end > 0.8, "nearly back in near the end: {at_end}");
                    }
                }
            }
        }
        // The old layout (children of 1 s in a 0.3 s group) fails the same check.
        let old = Hop { child_duration: 1.0, ..Hop::new(false, true, 1.0, 1.0) };
        assert!(!old.lands_drawn());
        assert_eq!(old.opacity_at(0.29), 0.0, "it was invisible when the group ended");
    }

    #[test]
    fn the_jump_is_while_invisible() {
        let h = Hop::new(false, true, 1.0, 1.0);
        let t = h.jump[1] * h.child_duration;
        assert!(h.opacity_at(t) < 0.01, "jumps at {t}: {}", h.opacity_at(t));
    }

    fn job(extra: serde_json::Map<String, serde_json::Value>) -> Island {
        let mut o = crate::jobj! {"title": "Grave Luck", "preset": "task", "state": "running", "provider": "claudeAgent",
            "parts": [{"type": "band", "segments": [{"title": "Reading", "secs": 30}]}]};
        o.extend(extra);
        Island::new("task-grave-luck", o)
    }

    #[test]
    fn the_logo_opens_the_thread_and_nothing_else() {
        let link = "t3code://threads/env-1/mcp%3Aab12";
        let i = job(crate::jobj! {"threadLink": link});
        let (x, slot, h) = (16.0, 30.0, 62.0);
        assert_eq!(logo_hit(&i, Point::new(31.0, 31.0), x, slot, h).as_deref(), Some(link), "the disc's centre");
        assert_eq!(logo_hit(&i, Point::new(13.0, 13.0), x, slot, h).as_deref(), Some(link), "its edge, a little outside");
        assert_eq!(logo_hit(&i, Point::new(80.0, 31.0), x, slot, h), None, "the title opens or closes the card as before");
        assert_eq!(logo_hit(&i, Point::new(31.0, 120.0), x, slot, h), None, "the body");
        // The waiting link stands in when the binding wrote no thread link.
        let w = job(crate::jobj! {"t3link": link});
        assert_eq!(logo_hit(&w, Point::new(31.0, 31.0), x, slot, h).as_deref(), Some(link));
        // No link, a link of another kind, or no provider mark: the press is the header's as before.
        assert_eq!(logo_hit(&job(crate::jobj! {}), Point::new(31.0, 31.0), x, slot, h), None);
        for bad in ["t3code://new?prompt=rm", "https://example.com", "t3code://threads/e/t/x"] {
            assert_eq!(logo_hit(&job(crate::jobj! {"threadLink": bad}), Point::new(31.0, 31.0), x, slot, h), None, "{bad}");
        }
        let mut o = job(crate::jobj! {"threadLink": link}).raw;
        o.remove("provider");
        assert_eq!(logo_hit(&Island::new("n", o), Point::new(31.0, 31.0), x, slot, h), None);
    }
}
