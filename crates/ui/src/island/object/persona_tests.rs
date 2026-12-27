//! Persona mode at the notch (`island::persona`): the island wears the persona while it lasts, his conversation alone
//! pulled down, Heimdall's own notch in his accent, thinking and speaking shown; Back ends it and Heimdall's
//! conversation returns.

use super::*;
use crate::island::chat::{ChatEntry, ChatKind, Heard};
use crate::island::persona::{PersonaLine, PersonaView, ACCENTS};

fn island() -> Island {
    Island::new(Display::MBP16, Box::new(Approx))
}

fn run_to(i: &mut Island, until: f64) {
    while let Some(d) = i.deadline().filter(|d| *d <= until) {
        i.apply(Event::Tick, d);
    }
    i.apply(Event::Tick, until);
}

fn view(lines: Vec<PersonaLine>, thinking: bool) -> Event {
    Event::Persona(Some(PersonaView { name: "Ada Byron".into(), accent: ACCENTS[1], thinking, lines }))
}

fn asked() -> Vec<PersonaLine> {
    vec![PersonaLine::Owner("What should I read first?".into())]
}

fn replied() -> Vec<PersonaLine> {
    let mut l = asked();
    l.push(PersonaLine::Persona("The book you keep avoiding.".into()));
    l
}

/// Heimdall's own conversation of the day.
fn heimdall_chat() -> Event {
    Event::Chat(vec![
        ChatEntry { at_ms: 1, kind: ChatKind::User("Heimdall, is the build green?".into()) },
        ChatEntry { at_ms: 2, kind: ChatKind::Heimdall { text: "Yes, all green.".into(), heard: Heard::Whole } },
    ])
}

fn open(i: &mut Island, t: f64) {
    i.apply(Event::Click(Target::Token(Token::Reply)), t);
    run_to(i, t + 1.5);
}

fn shown_chat(i: &Island) -> (Vec<ChatKind>, Option<PersonaHead>) {
    match i.scene() {
        Scene::Reply { chat, persona, paragraphs, notes, .. } => {
            assert!(chat.after.is_empty() && paragraphs.is_empty() && notes.is_empty() || persona.is_none());
            (chat.before.iter().chain(&chat.after).cloned().collect(), persona.clone())
        }
        other => panic!("not pulled down: {other:?}"),
    }
}

#[test]
fn the_mode_switches_the_panel_to_the_persona_and_back() {
    let mut i = island();
    i.apply(heimdall_chat(), 0.5);
    i.apply(Event::LastReply("Yes, all green.".into()), 0.6);
    i.apply(view(replied(), false), 1.0);
    open(&mut i, 1.2);
    let (rows, head) = shown_chat(&i);
    let head = head.expect("his header");
    assert_eq!((head.name.as_str(), head.accent), ("Ada Byron", ACCENTS[1]), "his name stays in the header");
    assert_eq!(rows, vec![ChatKind::User("What should I read first?".into()), ChatKind::Heimdall { text: "The book you keep avoiding.".into(), heard: Heard::Whole }], "his conversation alone");
    assert!(i.items().any(|(id, c, _)| &**id == "persona.tint" && matches!(&**c, Content::Panel { fill, .. } if fill.0[..3] == ACCENTS[1].0[..3])), "the panel wears his tint");
    assert!(i.targets().iter().any(|(t, _)| *t == Target::PersonaBack), "Back is offered");
    // The mode ends from the app (his voice said Heimdall's name): Heimdall's conversation in the same panel.
    i.apply(Event::Persona(None), 4.0);
    run_to(&mut i, 5.5);
    let (rows, head) = shown_chat(&i);
    assert!(head.is_none(), "no persona header");
    assert!(rows.contains(&ChatKind::User("Heimdall, is the build green?".into())), "Heimdall's conversation is back: {rows:?}");
    assert!(!i.items().any(|(id, _, _)| &**id == "persona.tint"));
}

#[test]
fn only_persona_lines_show_in_persona_mode() {
    let mut i = island();
    i.apply(heimdall_chat(), 0.5);
    i.apply(Event::LastReply("Yes, all green.".into()), 0.6);
    i.apply(view(asked(), false), 1.0);
    open(&mut i, 1.2);
    let (rows, _) = shown_chat(&i);
    assert_eq!(rows, vec![ChatKind::User("What should I read first?".into())]);
    // A reply of Heimdall's arriving meanwhile (a notice he spoke) stays out of the persona's panel.
    i.apply(Event::LastReply("A worker finished.".into()), 3.0);
    run_to(&mut i, 4.0);
    let (rows, _) = shown_chat(&i);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(!rows.iter().any(|r| matches!(r, ChatKind::Heimdall { text, .. } if text.contains("worker") || text.contains("green"))));
    // His answer joins it.
    i.apply(view(replied(), false), 5.0);
    run_to(&mut i, 6.0);
    assert_eq!(shown_chat(&i).0.len(), 2);
}

#[test]
fn back_ends_the_mode() {
    let mut i = island();
    i.apply(heimdall_chat(), 0.5);
    i.apply(view(replied(), false), 1.0);
    open(&mut i, 1.2);
    i.take_outputs();
    i.apply(Event::Click(Target::PersonaBack), 3.0);
    assert_eq!(i.take_outputs(), vec![Output::PersonaBack], "the app ends the mode");
    run_to(&mut i, 4.5);
    let (rows, head) = shown_chat(&i);
    assert!(head.is_none(), "Heimdall's panel at once, before the app answers");
    assert!(rows.contains(&ChatKind::User("Heimdall, is the build green?".into())));
    // The app's own end then changes nothing more; a second Back has nothing to end.
    i.apply(Event::Persona(None), 5.0);
    i.apply(Event::Click(Target::PersonaBack), 5.1);
    assert!(i.take_outputs().is_empty());
}

#[test]
fn typed_words_go_to_the_persona_while_the_mode_lasts() {
    let mut i = island();
    i.apply(view(vec![], false), 1.0);
    open(&mut i, 1.2);
    i.take_outputs();
    i.apply(Event::ComposerSent("and after that?".into()), 3.0);
    assert_eq!(i.take_outputs(), vec![Output::PersonaTyped("and after that?".into())]);
    i.apply(Event::Persona(None), 4.0);
    i.apply(Event::ComposerSent("back to you".into()), 4.5);
    assert_eq!(i.take_outputs(), vec![Output::Typed("back to you".into())]);
}

#[test]
/// Bug 2026-11-25T07-38-18 (Toby: "exactly the same as the normal one with Heimdall, just different colour schemes"):
/// Heimdall's helmet, waveform, dots and speaking row, only in his accent; no monogram disc anywhere.
fn the_notch_is_heimdall_s_own_in_his_accent() {
    let mut i = island();
    // At rest in the mode: Heimdall's helmet and waveform rest in the ears in his accent, drawn once.
    i.apply(view(vec![], false), 1.0);
    run_to(&mut i, 3.0);
    match i.scene() {
        Scene::Ears { left: Ear::Glyph(l), right: Ear::Glyph(r), target } => {
            assert_eq!((l.name.as_str(), l.palette.clone()), (crate::island::HELMET, vec![ACCENTS[1]]));
            assert_eq!((r.name.as_str(), r.palette.clone()), ("waveform", vec![ACCENTS[1]]));
            assert_eq!(*target, Some(Target::Token(Token::Reply)), "the notch opens his conversation");
        }
        other => panic!("the persona token: {other:?}"),
    }
    assert_eq!(i.needs_frames(3.0), FrameNeed::None, "nothing moves at rest");
    // His words heard and sent: the send arrow, then the thinking dots beside the helmet while he prepares.
    i.apply(Event::Sent, 4.0);
    i.apply(view(asked(), true), 4.01);
    run_to(&mut i, 4.5);
    assert_eq!(i.scene(), &Scene::Lip(Lip::Sent), "the decider's send arrow for his turn");
    run_to(&mut i, 7.0);
    match i.scene() {
        Scene::Ears { left: Ear::Glyph(l), right: Ear::Dots, .. } => assert_eq!((l.name.as_str(), l.palette.clone()), (crate::island::HELMET, vec![ACCENTS[1]])),
        other => panic!("thinking: {other:?}"),
    }
    // He speaks: Heimdall's speaking row (no header row), Stop in his accent.
    i.apply(view(replied(), false), 8.0);
    i.apply(Event::Speaking(true), 8.0);
    i.apply(Event::SpokenByPersona(true), 8.1);
    i.apply(Event::SpokenText(Some("The book you keep avoiding.".into())), 8.1);
    run_to(&mut i, 8.6);
    match i.scene() {
        Scene::Speaking { status: None, sentences, accent, .. } => {
            assert_eq!((sentences, *accent), (&vec!["The book you keep avoiding.".to_string()], Some(ACCENTS[1])));
        }
        other => panic!("speaking: {other:?}"),
    }
    let stop = i.frame(8.6).slots.into_iter().find(|s| &*s.id == "voice.helmet").expect("Stop in the left ear");
    assert!(matches!(&*stop.content, Content::Symbol { name, palette, .. } if name == layout::STOP && palette == &vec![ACCENTS[1]]), "{:?}", stop.content);
    assert!(!i.frame(8.6).slots.iter().any(|s| matches!(&*s.content, Content::Symbol { name, .. } if name.ends_with(".circle.fill"))), "no monogram disc");
    // Pulled down while thinking: the dots under his conversation.
    i.apply(Event::Speaking(false), 9.0);
    i.apply(view(asked(), true), 10.0);
    open(&mut i, 10.5);
    assert!(matches!(i.scene(), Scene::Reply { working: true, persona: Some(_), .. }));
    // Pulled down, quiet: Heimdall's helmet in his accent in the left ear, as Heimdall's own panel has it in white.
    let helmet = i.frame(11.0).slots.into_iter().find(|s| &*s.id == "ear.l").expect("the left ear");
    assert!(matches!(&*helmet.content, Content::Helmet { color, .. } if *color == ACCENTS[1]), "{:?}", helmet.content);
    // The mode ends: the notch rests empty again.
    i.apply(Event::Click(Target::ReplyBand), 13.0);
    i.apply(Event::Persona(None), 13.0);
    run_to(&mut i, 16.0);
    assert!(!i.frame(16.0).visible, "nothing draws once the mode ended");
}

/// Fresh review 23 Nov: in persona mode Heimdall's own lines ("Here's Ada.", a failure line) look as Heimdall's; only his
/// own lines wear his accent (Stop in it since 26 Nov, bug 2026-11-25T07-38-18), and it goes when Heimdall speaks after him.
#[test]
fn only_his_own_lines_wear_his_accent() {
    let mut i = island();
    i.apply(view(vec![], false), 1.0);
    run_to(&mut i, 2.0);
    let header = |i: &Island| match i.scene() {
        Scene::Speaking { status: None, accent, .. } => *accent,
        other => panic!("speaking: {other:?}"),
    };
    // Heimdall's handing-over line.
    i.apply(Event::Speaking(true), 2.0);
    i.apply(Event::SpokenByPersona(false), 2.1);
    i.apply(Event::SpokenText(Some("Here's Ada.".into())), 2.1);
    run_to(&mut i, 2.6);
    assert_eq!(header(&i), None, "Heimdall's line is Heimdall's");
    // His line, joined to it.
    i.apply(Event::SpokenByPersona(true), 2.7);
    i.apply(Event::SpokenText(Some("The book you keep avoiding.".into())), 2.7);
    run_to(&mut i, 3.2);
    assert_eq!(header(&i), Some(ACCENTS[1]));
    // Heimdall's failure line after him.
    i.apply(Event::SpokenByPersona(false), 3.3);
    i.apply(Event::SpokenText(Some("Ada couldn't answer; say Heimdall to come back.".into())), 3.3);
    run_to(&mut i, 3.8);
    assert_eq!(header(&i), None);
}

#[test]
fn scrolled_persona_fades_into_its_own_surface() {
    let mut i = island();
    i.apply(view((0..30).flat_map(|_| replied()).collect(), false), 1.0);
    open(&mut i, 1.2);
    assert!(i.items().any(|(id, c, _)| &**id == "reply.fade.top"
        && matches!(&**c, Content::FadeTop { on: true, surface } if *surface == Rgba([11, 21, 17, 255]))));
}
