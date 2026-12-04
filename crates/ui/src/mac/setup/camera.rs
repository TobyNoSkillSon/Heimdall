//! Setup's Camera step (personal edition only; camera and gaze, night 1120, docs/personal/gaze.md): one card for the
//! camera Seeing can record with, and two tiles, Allow Camera (asks macOS while the user is there to answer) and Not now.
//! Allowing it never turns the camera on: the switch stays off until he says "camera on" (his default of 19 Nov).
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::sel;
use objc2_app_kit::{NSAutoresizingMaskOptions as Mask, NSTextField};
use objc2_foundation::MainThreadMarker;

use super::kit::*;
use super::pages::*;
use super::super::util::{rect, FlippedView};
use super::CARD;
use crate::model::PermissionState;

const HEAD: f64 = 80.0;
/// ---- t3native ---- the card's height with the calibration note: a third line, with the same margin below it as
/// above the heading (round 3: at 80 the note sat 6 pt from the card's bottom edge).
const HEAD_NOTE: f64 = 92.0;

/// The card's height and its rows' tops (heading, line, note) with or without the note: the glyph and the state words
/// stay centred on the card.
pub(crate) fn layout(note: bool) -> (f64, f64, f64, f64) {
    if note { (HEAD_NOTE, 16.0, 37.0, 56.0) } else { (HEAD, 20.0, 41.0, 0.0) }
}

pub(crate) struct CameraPage {
    pub frame: Frame,
    pub allow: Retained<Pad>,
    pub not_now: Retained<Pad>,
    pub status: Retained<NSTextField>,
}

/// The tile's title and the card's state words for a grant.
pub(crate) fn words(state: PermissionState) -> (&'static str, &'static str) {
    match state {
        PermissionState::Granted => ("Allowed", "Allowed"),
        PermissionState::Denied => ("Open Settings…", "Not allowed"),
        _ => ("Allow Camera", ""),
    }
}

impl CameraPage {
    pub(crate) fn build(target: &AnyObject, mtm: MainThreadMarker) -> Self {
        let frame = Frame::scrolling(mtm);
        let doc = &frame.doc;
        heading(doc, "Camera", 28.0, H1_Y, mtm);
        let strip = FlippedView::new(rect(0.0, 0.0, 2.0 * TILE.0 + 10.0, TILE.1), mtm);
        let allow = Pad::new(rect(0.0, 0.0, TILE.0, TILE.1), Look::Tile { image: symbol("video", 22.0, 0.0), image_side: 26.0, title: "Allow Camera".into(), caption: None }, target, sel!(setupCamera:), 0, mtm);
        let not_now = Pad::new(rect(TILE.0 + 10.0, 0.0, TILE.0, TILE.1), Look::Tile { image: symbol("minus", 18.0, 0.0), image_side: 22.0, title: "Not now".into(), caption: None }, target, sel!(setupCamera:), 1, mtm);
        strip.addSubview(&allow);
        strip.addSubview(&not_now);
        centred(&strip, doc, CONTENT_Y);
        #[cfg(feature = "t3-coexist")]
        let note = crate::camera_note();
        #[cfg(not(feature = "t3-coexist"))]
        let note: Option<String> = None;
        let (height, head_y, line_y, note_y) = layout(note.is_some());
        let card = Plate::card(rect(0.0, 0.0, CARD, height), mtm);
        let plate = Plate::new(rect(16.0, (height - 52.0) / 2.0, 52.0, 52.0), 12.0, mtm);
        plate.set_fill(Some(hex(0x141418, 1.0)));
        plate.set_ring(Some((white(0.12), 0.5)));
        let glyph = image_view(rect(12.0, 12.0, 28.0, 28.0), symbol("eye", 22.0, 0.0), Some(&blue()), mtm);
        plate.addSubview(&glyph);
        card.addSubview(&plate);
        let head = text(&card, "Where you look, with your view, while Seeing is on.", &semibold(15.0), &t1(), 82.0, head_y, CARD - 82.0 - 150.0, left(), mtm);
        head.setAutoresizingMask(Mask::ViewWidthSizable);
        let line = text(&card, "Off until you say “camera on”.", &regular(13.0), &t2(), 82.0, line_y, CARD - 82.0 - 150.0, left(), mtm);
        line.setAutoresizingMask(Mask::ViewWidthSizable);
        // ---- t3native ---- the calibration copied from the installed Heimdall at the first run, said once here.
        if let Some(note) = note {
            let n = text(&card, &note, &regular(12.0), &t3(), 82.0, note_y, CARD - 82.0 - 150.0, left(), mtm);
            n.setAutoresizingMask(Mask::ViewWidthSizable);
        }
        let status = text(&card, "", &regular(13.0), &t3(), CARD - 150.0, height / 2.0 - 10.0, 134.0, right(), mtm);
        status.setAutoresizingMask(Mask::ViewMinXMargin);
        Band::wrap(doc, &card, CONTENT_Y + TILE.1 + 18.0, CARD, super::SIDE, mtm);
        frame.set_height(CONTENT_Y + TILE.1 + 18.0 + height + 20.0);
        let page = Self { frame, allow, not_now, status };
        page.sync(PermissionState::NotDetermined, false);
        page
    }

    /// Shows the grant; `declined`: Not now was the choice.
    pub(crate) fn sync(&self, state: PermissionState, declined: bool) {
        let (tile, card) = words(state);
        self.allow.set_look(Look::Tile { image: symbol(if state == PermissionState::Granted { "checkmark" } else { "video" }, 22.0, 0.0), image_side: 26.0, title: tile.into(), caption: None });
        self.allow.set_selected(state == PermissionState::Granted || !declined);
        self.not_now.set_selected(state != PermissionState::Granted && declined);
        self.not_now.setHidden(state == PermissionState::Granted);
        // Alone once allowed: the tile moves to the strip's middle (the render of 20 Nov showed it off-centre).
        let x = if state == PermissionState::Granted { (TILE.0 + 10.0) / 2.0 } else { 0.0 };
        self.allow.setFrameOrigin(objc2_foundation::NSPoint::new(x, 0.0));
        retext(&self.status, card, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Round 3: the calibration note's line keeps the heading's top margin below it (it sat 6 pt from the bottom edge).
    #[test]
    fn wizard_the_camera_cards_note_keeps_its_margin_from_the_bottom_edge() {
        for note in [false, true] {
            let (height, head_y, line_y, note_y) = layout(note);
            let last = if note { note_y + 16.0 } else { line_y + 17.0 };
            assert!(height - last >= head_y - 4.0, "note {note}: {} pt below the last line, {head_y} above the heading", height - last);
            assert!(line_y - head_y >= 19.0 && (!note || note_y - line_y >= 17.0), "rows overlap: {head_y} {line_y} {note_y}");
        }
        assert_eq!(layout(false).0, HEAD, "the personal card is unchanged");
    }

    #[test]
    fn wizard_the_camera_tile_says_what_a_click_does() {
        assert_eq!(words(PermissionState::NotDetermined).0, "Allow Camera");
        assert_eq!(words(PermissionState::Granted), ("Allowed", "Allowed"));
        assert_eq!(words(PermissionState::Denied).0, "Open Settings…", "macOS asks once; a refusal opens the pane");
    }
}
