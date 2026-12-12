//! night1206 secret (bug note 2026-12-06T23-47-01): Heimdall's own secret card. The relay needed the Mac password and
//! asked in T3 Code, where the user got no notification; `ask_secret` now shows this card in the notch. Its secure field's
//! text never enters the island's state: only whether it holds something does, and the value leaves once, as
//! `Output::AskSecret`, never as a card answer.

use super::{Approx, Event, Island, Output, Target};
use crate::agent_notice::{secret_card, AgentNoticeAction};
use crate::island::object::{Content, Display};
use crate::model::SecretText;

const ID: &str = "secret:abc123";
const SENTINEL: &str = "SENTINEL-hunter2-7f3a";

fn island_with_card() -> Island {
    let mut i = Island::new(Display::MBP16, Box::new(Approx));
    let card = secret_card(ID, "Mac password", "powermetrics needs sudo for the night energy run.", None, Some("powermetrics -n 1"), u64::MAX);
    i.apply(Event::Notice { notice: card, body: None }, 0.0);
    i.apply(Event::Tick, 1.5);
    i
}

fn texts(i: &Island, t: f64) -> Vec<String> {
    i.frame(t).slots.iter().filter_map(|s| match &*s.content { Content::Text { lines, .. } => Some(lines.join(" ")), _ => None }).collect()
}

fn targets(i: &Island, t: f64) -> Vec<Target> {
    i.frame(t).slots.iter().filter_map(|s| match &*s.content { Content::Field { owner, .. } => Some(owner.clone()), _ => None }).collect()
}

#[test]
fn the_secret_card_draws_its_label_reason_command_secure_field_and_buttons() {
    let i = island_with_card();
    let t = texts(&i, 1.5);
    let all = t.join(" | ");
    for want in ["Mac password", "powermetrics needs sudo", "sudo powermetrics -n 1", "Password", "OK", "Cancel"] {
        assert!(all.contains(want), "{want:?} drawn: {all}");
    }
    assert_eq!(targets(&i, 1.5), vec![Target::AskSecret(ID.into())], "one field, the secure one");
    assert!(i.frame(1.5).slots.iter().any(|s| matches!(&*s.content, Content::Symbol { name, .. } if name == "lock.circle.fill")), "a lock, not a question mark");
}

#[test]
fn the_value_leaves_once_as_ask_secret_and_the_card_closes() {
    let mut i = island_with_card();
    i.apply(Event::AskSecretEmpty { id: ID.into(), empty: false }, 1.6);
    i.apply(Event::Tick, 2.0);
    assert!(!texts(&i, 2.0).iter().any(|t| t == "Password"), "the placeholder goes while it holds something");
    assert!(i.take_outputs().is_empty(), "typing sends nothing");
    i.apply(Event::AskSecretSent { id: ID.into(), secret: SecretText::new(SENTINEL) }, 2.1);
    let out = i.take_outputs();
    assert_eq!(out, vec![Output::AskSecret { id: ID.into(), secret: SecretText::new(SENTINEL) }]);
    assert!(!format!("{out:?}").contains(SENTINEL), "never printed");
    i.apply(Event::Tick, 3.5);
    assert!(targets(&i, 3.5).is_empty(), "the card is gone");
    assert!(!texts(&i, 3.5).iter().any(|t| t.contains(SENTINEL)));
    // A second send for the gone card does nothing.
    i.apply(Event::AskSecretSent { id: ID.into(), secret: SecretText::new(SENTINEL) }, 3.6);
    assert!(i.take_outputs().is_empty());
}

#[test]
fn empty_sends_nothing_and_cancel_or_esc_dismisses() {
    let mut i = island_with_card();
    i.apply(Event::AskSecretSent { id: ID.into(), secret: SecretText::new("  ") }, 1.6);
    assert!(i.take_outputs().is_empty(), "an empty field sends nothing");
    i.apply(Event::Click(Target::AskSecretCancel(ID.into())), 1.7);
    assert_eq!(i.take_outputs(), vec![Output::Notice(AgentNoticeAction::Dismiss { request_id: ID.into() })]);
    let mut i = island_with_card();
    i.apply(Event::AskDismiss(ID.into()), 1.7);
    assert_eq!(i.take_outputs(), vec![Output::Notice(AgentNoticeAction::Dismiss { request_id: ID.into() })]);
}

#[test]
fn ok_is_a_target_only_once_something_is_typed_and_digits_answer_nothing() {
    let mut i = island_with_card();
    let has_ok = |i: &Island, t: f64| i.frame(t).slots.iter().any(|s| s.id.ends_with("secret.ok.lit"));
    assert!(!has_ok(&i, 1.5));
    i.apply(Event::AskDigit(1), 1.55);
    assert!(i.take_outputs().is_empty(), "Option and a digit answer nothing");
    i.apply(Event::AskSecretEmpty { id: ID.into(), empty: false }, 1.6);
    i.apply(Event::Tick, 2.5);
    assert!(has_ok(&i, 2.5));
    // A secret for another (plain) card id never leaves.
    i.apply(Event::AskSecretSent { id: "ask-1".into(), secret: SecretText::new(SENTINEL) }, 2.6);
    assert!(i.take_outputs().is_empty());
}
