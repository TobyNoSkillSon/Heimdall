//! Hand motions at the notch: his left hand up rests in the ears, a motion's result shows for a moment, nothing at
//! rest.

use super::sim::{self, Config, Scenario, Step};
use super::*;
use crate::island::hand_bar::{HandAction, HandBar};

fn island() -> Island {
    Island::new(Display::MBP16, Box::new(Approx))
}

fn run_to(i: &mut Island, until: f64) {
    while let Some(d) = i.deadline().filter(|d| *d <= until) {
        i.apply(Event::Tick, d);
    }
    i.apply(Event::Tick, until);
}

fn ears(i: &Island) -> Option<(String, String)> {
    match i.scene() {
        Scene::Ears { left: Ear::Glyph(l), right: Ear::Glyph(r), .. } => Some((l.name.clone(), r.name.clone())),
        _ => None,
    }
}

#[test]
fn his_raised_hand_rests_in_the_ears_and_goes_with_it() {
    let mut i = island();
    i.apply(Event::HandBar(HandBar::Armed { watch: true }), 1.0);
    run_to(&mut i, 2.0);
    assert_eq!(ears(&i), Some(("hand.raised.fill".into(), "eye".into())), "watch-only: the eye");
    assert_eq!((i.needs_frames(2.0), i.deadline()), (FrameNeed::None, None), "drawn once, nothing runs while it is up");
    i.apply(Event::HandBar(HandBar::Armed { watch: false }), 2.5);
    run_to(&mut i, 3.5);
    assert_eq!(ears(&i), Some(("hand.raised.fill".into(), "hand.point.up.left.fill".into())), "acting");
    i.apply(Event::HandBar(HandBar::Off), 4.0);
    run_to(&mut i, 5.5);
    assert!(!i.frame(5.5).visible, "nothing drawn at rest");
    assert_eq!(i.deadline(), None, "no timer at rest");
}

#[test]
fn a_result_shows_for_a_moment_then_the_hand_again() {
    let mut i = island();
    i.apply(Event::HandBar(HandBar::Armed { watch: false }), 1.0);
    i.apply(Event::HandAction(HandAction::SpaceRight), 2.0);
    assert!(matches!(i.scene(), Scene::Stack { words, .. } if words == "Space Right"), "{:?}", i.scene());
    run_to(&mut i, 2.0 + HAND_MOMENT + 0.4);
    assert!(ears(&i).is_some(), "{:?}", i.scene());
}

#[test]
fn heimdalls_voice_keeps_the_island_while_the_hand_is_up() {
    let mut i = island();
    i.apply(Event::Speaking(true), 1.0);
    i.apply(Event::SpokenText(Some("A long answer.".into())), 1.1);
    i.apply(Event::HandBar(HandBar::Armed { watch: true }), 2.0);
    run_to(&mut i, 2.8);
    assert!(matches!(i.scene(), Scene::Speaking { .. }), "{:?}", i.scene());
    assert!(i.targets().iter().any(|(t, _)| *t == Target::StopSpeech), "Stop stays");
}

#[test]
fn the_notch_still_opens_the_last_turn_while_the_hand_is_up() {
    let mut i = island();
    i.apply(Event::LastReply("The build is green.".into()), 0.5);
    i.apply(Event::HandBar(HandBar::Armed { watch: true }), 1.0);
    run_to(&mut i, 3.0);
    match i.scene() {
        Scene::Ears { target, .. } => assert_eq!(*target, Some(Target::Token(Token::Reply))),
        other => panic!("{other:?}"),
    }
}

/// Watch-only never claims a change: the eye, and the words say "would".
#[test]
fn watch_only_never_claims_an_action_it_did_not_do() {
    for action in [HandAction::WouldScrollUp, HandAction::WouldScrollDown, HandAction::WouldSpaceLeft, HandAction::WouldSpaceRight, HandAction::WouldClick] {
        let (icon, words) = action.look();
        assert!(icon == "eye" && words.starts_with("Would"), "{words}");
        assert!(!action.trouble());
    }
    for action in [HandAction::NoGaze, HandAction::NeedsAccessibility, HandAction::Unavailable] {
        assert!(action.trouble(), "{action:?}: orange");
    }
}

#[test]
fn a_pending_question_keeps_its_controls_and_a_result_rides_on_it() {
    let mut i = island();
    let mut n = crate::agent_notice::AgentNotice::line("q", "Publish it?", crate::agent_notice::NoticeKind::Info);
    n.action = Some(crate::agent_notice::NoticeAction::single("q", "Publish it?", &["Publish", "Hold draft"], u64::MAX / 4));
    i.apply(Event::Notice { notice: n, body: None }, 1.0);
    run_to(&mut i, 2.0);
    i.apply(Event::HandBar(HandBar::Armed { watch: true }), 2.5);
    i.apply(Event::HandAction(HandAction::WouldClick), 2.6);
    run_to(&mut i, 2.9);
    match i.scene() {
        Scene::Question { status: Some((_, words)), .. } => assert_eq!(words, "Would Click"),
        other => panic!("{other:?}"),
    }
    assert!(i.targets().iter().any(|(t, _)| matches!(t, Target::AskPick { .. })), "its answers still take clicks");
}

#[test]
fn hand_scenarios_hold_every_invariant() {
    let configs = [Config::default(), Config { fps: 60.0, ..Config::default() }, Config { jitter: Some(5), ..Config::default() }];
    let cards: Vec<_> = gallery::all().into_iter().filter(|c| c.name.starts_with("hand_")).collect();
    assert!(cards.len() >= 15);
    for card in cards {
        for cfg in &configs {
            let r = sim::run(&card.scenario, cfg);
            assert!(r.ok(), "{}: {:#?}", card.name, r.findings);
        }
    }
    let busy = Scenario::new(
        "hand_busy",
        "Hands while it talks",
        vec![
            (0.1, Step::Ev(Event::Speaking(true))),
            (0.2, Step::Ev(Event::SpokenText(Some("The build is green.".into())))),
            (0.8, Step::Ev(Event::HandBar(HandBar::Armed { watch: false }))),
            (1.4, Step::Ev(Event::HandAction(HandAction::Clicked))),
            (1.45, Step::Ev(Event::SpeechCut)),
            (2.6, Step::Ev(Event::HandBar(HandBar::Off))),
        ],
    );
    for cfg in &configs {
        let r = sim::run(&busy, cfg);
        assert!(r.ok(), "{:#?}", r.findings);
    }
}
