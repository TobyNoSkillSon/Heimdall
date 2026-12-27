//! Foster item 3 (3 Dec): the island holds at every display scaling. System Settings ▸ Displays offers a built-in
//! display at sizes from "Larger Text" to "More Space"; AppKit reports each as a screen of that many points, and the
//! notch, a fixed piece of glass, as that many points too (about 24 pt deep at a 14" Larger Text, about 38 pt at a 16"
//! More Space). Every gallery card plays at each size under every invariant (I10: the shape inside its window; I5:
//! content inside the shape and nothing under the camera housing), and the default sizes lay out as they always did.

use super::geom::{NOTCH_H, NOTCH_W};
use super::sim::{self, Config};
use super::*;
use crate::agent_notice::{AgentNotice, AskOption, AskQuestion, GrantItem, NoticeAction, NoticeKind};

const MBP14: (f64, f64) = (1512.0, 982.0);
const MBP16: (f64, f64) = (1728.0, 1117.0);

/// A built-in display at `w` × `h` points whose default size is `base`: the notch's points scale with the points the
/// panel shows (its physical size is fixed; at the default it is the design's 185 × 32).
fn built_in(w: f64, h: f64, base: (f64, f64)) -> Display {
    Display { width: w, height: h, scale: 2.0, notch: Some((NOTCH_W * w / base.0, NOTCH_H * h / base.1)) }
}

/// The 14" and 16" MacBook Pro at each scaling System Settings offers (approximate: Apple lists them as "Larger Text"
/// to "More Space"; the middle two are the defaults).
fn built_ins() -> Vec<(&'static str, Display)> {
    vec![
        ("14-inch Larger Text", built_in(1147.0, 745.0, MBP14)),
        ("14-inch 1352", built_in(1352.0, 878.0, MBP14)),
        ("14-inch default", built_in(1512.0, 982.0, MBP14)),
        ("14-inch More Space", built_in(1800.0, 1169.0, MBP14)),
        ("16-inch Larger Text", built_in(1312.0, 848.0, MBP16)),
        ("16-inch 1496", built_in(1496.0, 967.0, MBP16)),
        ("16-inch default", built_in(1728.0, 1117.0, MBP16)),
        ("16-inch More Space", built_in(2056.0, 1329.0, MBP16)),
    ]
}

/// External displays: no notch, a band stands in for it.
fn externals() -> Vec<(&'static str, Display)> {
    vec![
        ("1280 x 800", Display { width: 1280.0, height: 800.0, scale: 1.0, notch: None }),
        ("1920 x 1080", Display { width: 1920.0, height: 1080.0, scale: 1.0, notch: None }),
        ("2560 x 1440", Display { width: 2560.0, height: 1440.0, scale: 1.0, notch: None }),
    ]
}

fn ask_event(id: &str, questions: Vec<AskQuestion>) -> Event {
    let mut n = AgentNotice::line(id, "Pick", NoticeKind::Info);
    n.action = Some(NoticeAction::Ask { request_id: id.into(), questions, expires_ms: 600_000, countdown: false });
    Event::Notice { notice: n, body: None }
}

fn question(id: &str, labels: &[&str]) -> AskQuestion {
    AskQuestion {
        id: id.into(),
        header: None,
        text: format!("{id}: which?"),
        multi_select: false,
        allow_other: true,
        context: None,
        field: None,
        options: labels.iter().map(|l| AskOption { label: (*l).into(), description: None, grant: vec![] }).collect(),
    }
}

/// The review's 40-folder delete (`ask_tests::a_batch_of_forty_names_scrolls_in_one_well`), as one card.
fn forty_folders() -> Event {
    let names: Vec<String> = (0..40).map(|k| format!("models--mlx-community--Qwen3-Coder-30B-A3B-Instruct-{k}bit")).collect();
    let mut q = question("q1", &["Delete all 40", "Keep them"]);
    q.options[0].grant = vec![
        GrantItem::Size { count: 40, bytes: 28_600_000_000, complete: true },
        GrantItem::Batch { folder: "~/.cache/huggingface/hub".into(), names },
    ];
    ask_event("g", vec![q])
}

/// The grant list's shown height and line height, if the card has one that scrolls.
fn grant_list(i: &Island) -> Option<(f64, f64)> {
    i.layout().items.iter().find_map(|it| match &*it.content {
        Content::Body { h, line_h, .. } if it.id.ends_with(".grant.list") => Some((*h, *line_h)),
        _ => None,
    })
}

/// The sizes as Toby's MacBook Pro shows them by default are the design itself: the 16" default is `Display::MBP16`
/// exactly, and the 14" default (the same 32 pt notch) lays every scene out as the 16" does where the screen's size
/// plays no part.
#[test]
fn the_default_scalings_are_the_design() {
    assert_eq!(built_in(1728.0, 1117.0, MBP16), Display::MBP16);
    let d14 = built_in(1512.0, 982.0, MBP14);
    assert_eq!(d14.notch, Some((NOTCH_W, NOTCH_H)));
    let m = Approx;
    let scenes = [
        Scene::Lip(Lip::Dots),
        Scene::Lip(Lip::Peek),
        Scene::Ears { left: Ear::Glyph(Glyph::new("eye")), right: Ear::Glyph(Glyph::new("hourglass")), target: None },
        Scene::Stack { icon: Glyph::new("eye"), words: "Screen Recording is off for Heimdall".into(), button: None },
        Scene::Lines { text: "The build is green and every test passed on the first run this morning.".into() },
        Scene::Listening,
    ];
    for s in &scenes {
        let (a, b) = (layout::layout(s, &Display::MBP16, &m), layout::layout(s, &d14, &m));
        assert_eq!((a.w, a.h, a.items.len()), (b.w, b.h, b.items.len()), "{s:?}");
        for (x, y) in a.items.iter().zip(&b.items) {
            assert_eq!((&x.id, x.rect), (&y.id, y.rect), "{s:?}");
        }
        assert_eq!(a.targets, b.targets, "{s:?}");
    }
    // The pinned numbers of the design (`tests::sizes_follow_content`): unchanged at both defaults.
    for d in [Display::MBP16, d14] {
        let ears = layout::layout(&scenes[2], &d, &m);
        assert_eq!((ears.w, ears.h), (285.0, 32.0));
        assert_eq!(layout::layout(&scenes[0], &d, &m).h, layout::LIP_H);
        assert_eq!(layout::reply_max_w(&d), layout::WIDE_W);
    }
    // Their window and the deepest shape in it.
    assert_eq!(Display::MBP16.island_max_h(), 1117.0 / 2.0 + 80.0);
    assert_eq!(d14.island_max_h(), 982.0 / 2.0 + 80.0);
    for d in [Display::MBP16, d14] {
        assert!(d.shape_max_h() < d.island_max_h() && d.shape_max_h() * 1.012 < d.island_max_h(), "room for the spring's overshoot");
    }
}

/// At a deeper notch (More Space) every row below it moves down by the difference, the ears stay centred in its band
/// and the shape is that much deeper; at a shallower one (Larger Text) the same, upward. Nothing column-side sits in
/// the band either way.
#[test]
fn rows_follow_the_notchs_depth_at_every_scaling() {
    let m = Approx;
    let scenes = [
        Scene::Lip(Lip::Dots),
        Scene::Lip(Lip::Peek),
        Scene::Stack { icon: Glyph::new("eye"), words: "Screen Recording is off for Heimdall".into(), button: None },
        Scene::Lines { text: "The build is green.\nEvery test passed.".into() },
        Scene::Listening,
    ];
    for (name, d) in built_ins() {
        let (nw, nh) = d.notch_size();
        let dy = nh - NOTCH_H;
        // The same display with the design's notch depth: the template the rows are placed on.
        let flat = Display { notch: Some((nw, NOTCH_H)), height: d.height - 2.0 * dy, ..d };
        for s in &scenes {
            let (l, t) = (layout::layout(s, &d, &m), layout::layout(s, &flat, &m));
            assert!((l.h - (t.h + dy)).abs() < 1e-9, "{name} {s:?}: {} deep, the template {} + {dy}", l.h, t.h);
            assert_eq!(l.w, t.w, "{name} {s:?}: the width is the notch's and the content's, not its depth");
            for (a, b) in l.items.iter().zip(&t.items) {
                if b.ear {
                    assert!((a.rect.mid_y() - nh / 2.0).abs() < 1e-6, "{name} {s:?}: ear {} centred in the band", a.id);
                } else if b.rect.y >= NOTCH_H {
                    assert!((a.rect.y - (b.rect.y + dy)).abs() < 1e-9, "{name} {s:?}: {} follows the notch's bottom edge", a.id);
                }
                let under_camera = a.rect.max_x() > -nw / 2.0 + 0.5 && a.rect.x < nw / 2.0 - 0.5 && a.rect.y < nh - 0.5;
                assert!(a.ear || !under_camera, "{name} {s:?}: {} {:?} under the {nh:.1} pt notch", a.id, a.rect);
                assert!(a.rect.max_y() <= l.h + 0.5, "{name} {s:?}: {} inside the shape", a.id);
            }
        }
    }
}

/// Every gallery card, at every scaling of the 14" and 16" built-in displays (a card made for a display without a
/// notch: on each external display), passes every invariant: the shape inside its window (I10), content inside the
/// shape and clear of the camera housing (I5), sized to content, symmetric.
#[test]
fn every_gallery_card_holds_at_every_display_scaling() {
    for c in gallery::all() {
        let displays = if c.scenario.display.has_notch() { built_ins() } else { externals() };
        for (name, d) in displays {
            let r = sim::run(&c.scenario.clone().on(d), &Config::default());
            assert!(r.ok(), "{} on the {name} ({} x {} pt): {:#?}", c.name, d.width, d.height, r.findings);
        }
    }
}

/// A question under six lines of his words: on a short display his words give way so the card stays whole inside the
/// island's window (the bound was 40 pt deeper than the window, so the card's foot was cut off at Larger Text).
#[test]
fn a_question_under_his_words_stays_inside_the_window_at_every_scaling() {
    let words = [
        "I checked the three branches you named and only the second one still builds after this morning's rebase.",
        "The first fails on a missing import in the settings crate, and the third has a test that waits forever.",
        "I can fix the import now and leave the waiting test for tonight's pass, or stop here and wait for you.",
    ];
    for (name, d) in built_ins().into_iter().chain(externals()) {
        let mut i = Island::new(d, Box::new(Approx));
        i.apply(Event::Speaking(true), 0.0);
        for (k, w) in words.iter().enumerate() {
            i.apply(Event::SpokenText(Some((*w).into())), 0.1 + k as f64 * 0.1);
        }
        let mut q = question("q1", &["Fix the import", "Leave it for tonight", "Stop here"]);
        q.text = "Fix the missing import in the settings crate now and leave the hanging test for tonight's pass?".into();
        i.apply(ask_event("q", vec![q]), 0.5);
        i.apply(Event::Tick, 1.5);
        let l = i.layout();
        assert!(l.items.iter().any(|it| it.id.starts_with("q.")), "{name}: the card shows: {:?}", l.class);
        // Below the default scalings the bound is the window less the overshoot; at the defaults and taller the tuned
        // bound holds, and this card is well inside the window there.
        let bound = if d.below_default() { d.shape_max_h() } else { d.island_max_h() };
        assert!(l.h <= bound + 0.5, "{name}: {:.1} deep in a {:.1} window", l.h, d.island_max_h());
        for it in l.items.iter().filter(|it| it.rect.h > 0.0) {
            assert!(it.rect.max_y() <= l.h + 0.5, "{name}: {} {:?} below the shape ({:.1})", it.id, it.rect, l.h);
        }
        let f = i.frame(1.5);
        assert!(f.shape.h <= d.island_max_h() + 0.5, "{name}: the shape {:.1} past its window {:.1}", f.shape.h, d.island_max_h());
    }
}

/// The 40-folder delete: at both defaults its list shows twelve names, as before; on a display too short for that it
/// shows fewer (never fewer than `GRANT_LIST_MIN`), so the card and its lip stay inside the window and the option still
/// takes his click.
#[test]
fn a_long_grant_list_shortens_only_where_the_window_is_short() {
    use super::layout::{GRANT_LIST_LINES, GRANT_LIST_MIN};
    let pick = Target::AskPick { id: "g".into(), question: 0, option: 0 };
    for (name, d) in built_ins().into_iter().chain(externals()) {
        let mut i = Island::new(d, Box::new(Approx));
        i.apply(forty_folders(), 0.0);
        i.apply(Event::Tick, 2.0);
        let (h, line_h) = grant_list(&i).unwrap_or_else(|| panic!("{name}: the names scroll in a list"));
        let lines = (h / line_h).round() as usize;
        assert!((GRANT_LIST_MIN..=GRANT_LIST_LINES).contains(&lines), "{name}: {lines} lines");
        let bound = if d.below_default() { d.shape_max_h() } else { d.island_max_h() };
        assert!(i.layout().h <= bound + 0.5, "{name}: the card {:.1} deep in a {:.1} window", i.layout().h, d.island_max_h());
        assert!(i.targets().iter().any(|(t, _)| *t == pick), "{name}: the option takes his click");
        if d.height >= 982.0 {
            assert_eq!(lines, GRANT_LIST_LINES, "{name}: as before on a display of the default size or larger");
        }
    }
    let mut small = Island::new(built_in(1147.0, 745.0, MBP14), Box::new(Approx));
    small.apply(forty_folders(), 0.0);
    small.apply(Event::Tick, 2.0);
    let (h, line_h) = grant_list(&small).expect("a list");
    assert!(((h / line_h).round() as usize) < GRANT_LIST_LINES, "the 14-inch at Larger Text shows fewer names at a time");
}

/// The pulled-down conversation scrolled: the part above its window shows blurred under the top bar (the veil), and
/// its blurred lines sit exactly over the sharp ones at a deeper notch (16-inch More Space) and a shallower one
/// (14-inch Larger Text), as at the default: the same body offset lands at the same island point in both, the veil's
/// band edge moves with the rows, and a veil with nothing to show stays without height.
#[test]
fn the_veil_stays_over_the_sharp_lines_at_every_notch_depth() {
    let paragraphs: Vec<String> = (0..40).map(|k| format!("Line {k} of a long reply that keeps going so the conversation scrolls.")).collect();
    let reply = |scroll: f64| Scene::Reply {
        copied: false,
        secret: false,
        secret_empty_said: false,
        paragraphs: paragraphs.clone(),
        notes: vec![],
        chat: Default::default(),
        follow: false,
        tail: false,
        ask: None,
        status: None,
        level: 0,
        flat: true,
        scroll,
        hot: false,
        composer_empty: true,
        composer_lines: 1,
        attached: vec![],
        working: false,
        persona: None,
    };
    let body = |l: &layout::Layout, id: &str| -> Option<(Rect, f64, f64, f64)> {
        l.items.iter().find(|it| &*it.id == id).and_then(|it| match &*it.content {
            Content::Body { h, scroll, veil, .. } => Some((it.rect, *h, *scroll, *veil)),
            _ => None,
        })
    };
    let m = Approx;
    for d in [Display::MBP16, built_in(2056.0, 1329.0, MBP16), built_in(1147.0, 745.0, MBP14), built_in(1800.0, 1169.0, MBP14)] {
        let (_, nh) = d.notch_size();
        let dy = nh - NOTCH_H;
        let flat = Display { notch: d.notch.map(|(w, _)| (w, NOTCH_H)), height: d.height - 2.0 * dy, ..d };
        for scroll in [3.0, 120.0, 400.0] {
            let (l, t) = (layout::layout(&reply(scroll), &d, &m), layout::layout(&reply(scroll), &flat, &m));
            let (sharp, _, s_scroll, _) = body(&l, "reply.body").expect("the reply's body");
            let (veil, vh, v_scroll, band) = body(&l, "reply.body.veil").expect("its veil");
            let (_, _, _, t_band) = body(&t, "reply.body.veil").expect("the template's veil");
            assert!((band - (t_band + dy)).abs() < 1e-9, "{d:?} at {scroll}: the band's edge follows the rows");
            if vh > 0.0 {
                // Body offset s shows at rect.y + s - scroll in each: the same island point for the veil and the lines.
                assert!(((veil.y - v_scroll) - (sharp.y - s_scroll)).abs() < 1e-9, "{d:?} at {scroll}: veil {veil:?} ({v_scroll}) off the lines {sharp:?} ({s_scroll})");
                assert!((veil.h - vh).abs() < 1e-9 && veil.y >= 0.0 && v_scroll >= 0.0, "{d:?} at {scroll}");
                assert!(veil.max_y() <= sharp.y + layout::VEIL_INTO + 1e-9, "{d:?} at {scroll}: the veil reaches no further into the window than at the default");
            } else {
                assert_eq!(veil.h, 0.0, "{d:?} at {scroll}: nothing to show, no height");
            }
        }
        // Not scrolled: no veil shows, at any notch.
        let l = layout::layout(&reply(0.0), &d, &m);
        let (veil, vh, _, _) = body(&l, "reply.body.veil").expect("its veil");
        assert_eq!((veil.y, veil.h, vh), (0.0, 0.0, 0.0), "{d:?}: an unscrolled veil stays without height");
    }
}
