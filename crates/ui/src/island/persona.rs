//! Persona mode at the notch: while the user talks with a persona (the personal edition's persona agents), the island is
//! that persona's. The public app never sends `UiUpdate::Persona`, and nothing here names anyone.
//!
//! The app sends the whole view on every change (`UiUpdate::Persona(Some)`), and `None` when the mode ends. While it
//! lasts the island is Heimdall's own (its layout, glyphs, motion and states) in the persona's accent (the user, 25 Nov
//! 07:38: "I want the interface to be exactly the same as the normal one with Heimdall, just different colour
//! schemes"). At the notch Heimdall's helmet and waveform rest in the ears in his accent, the thinking dots in the
//! right while he prepares an answer; while he speaks, Heimdall's speaking row with Stop in his accent. Pulled down,
//! Heimdall's panel tinted with his accent, his name and Back (`Target::PersonaBack`, `UiAction::PersonaEnd`) at the
//! top, his conversation alone (the user's words and his replies); the composer writes to him (`UiAction::PersonaTyped`).
//! Heimdall's own conversation comes back when the mode ends.

use super::chat::{ChatKind, Heard};
use super::object::Rgba;

/// One line of the persona's conversation, oldest first.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PersonaLine {
    /// The user's words to him (spoken or typed).
    Owner(String),
    /// His answer, as plain text.
    Persona(String),
}

/// Persona mode as the island shows it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PersonaView {
    /// The display name ("Ada Byron").
    pub name: String,
    /// His accent (the app's, from his persona.json): Heimdall's glyphs in it, the panel's tint.
    pub accent: Rgba,
    /// He is preparing an answer.
    pub thinking: bool,
    pub lines: Vec<PersonaLine>,
}

/// The persona accents, in Heimdall's palette and apart from the user's blue bubble and the alert orange: amber, sage,
/// lilac, rose, sky. The app gives each persona one.
pub const ACCENTS: [Rgba; 5] = [
    Rgba([0xF2, 0xB2, 0x4E, 255]),
    Rgba([0x6F, 0xD6, 0xA8, 255]),
    Rgba([0xBF, 0x8A, 0xF5, 255]),
    Rgba([0xF2, 0x8C, 0xB0, 255]),
    Rgba([0x7A, 0xD3, 0xE8, 255]),
];

/// Loki's accent (Heimdall's private mode, the app's docs/personal/loki.md): emerald, apart from every persona accent,
/// The user's blue and the alert orange.
pub const LOKI_ACCENT: Rgba = Rgba([0x2F, 0xD0, 0x8A, 255]);

/// How strong the panel's tint is: a wash, never a coloured panel.
pub const TINT: f64 = 0.10;

/// An accent for a key no one chose one for: stable per key.
pub fn accent_for(key: &str) -> Rgba {
    ACCENTS[key.bytes().fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize)) % ACCENTS.len()]
}

impl PersonaView {
    /// Heimdall's helmet in his accent: it rests in the left ear where Heimdall's own helmet would.
    pub fn helmet(&self) -> super::object::Glyph {
        super::object::Glyph::new(super::HELMET).colors(&[self.accent])
    }
    /// The conversation as the pull-down's rows: his words as the user's bubbles, his answers as replies.
    pub fn chat(&self) -> Vec<ChatKind> {
        self.lines
            .iter()
            .filter(|l| !matches!(l, PersonaLine::Owner(t) | PersonaLine::Persona(t) if t.trim().is_empty()))
            .map(|l| match l {
                PersonaLine::Owner(t) => ChatKind::User(t.clone()),
                PersonaLine::Persona(t) => ChatKind::Heimdall { text: t.clone(), heard: Heard::Whole },
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accents_and_his_helmet() {
        assert!(!ACCENTS.contains(&Rgba::BLUE) && !ACCENTS.contains(&Rgba::ORANGE));
        assert_eq!(accent_for("someone"), accent_for("someone"));
        let v = PersonaView { name: "Ada Byron".into(), accent: ACCENTS[2], thinking: false, lines: vec![] };
        assert_eq!((v.helmet().name.as_str(), v.helmet().palette), (crate::island::HELMET, vec![ACCENTS[2]]));
    }

    #[test]
    fn the_chat_is_his_lines_only() {
        let v = PersonaView { name: "Ada Byron".into(), accent: ACCENTS[0], thinking: false, lines: vec![PersonaLine::Owner("Why order?".into()), PersonaLine::Persona(" ".into()), PersonaLine::Persona("Because chaos.".into())] };
        assert_eq!(v.chat(), vec![ChatKind::User("Why order?".into()), ChatKind::Heimdall { text: "Because chaos.".into(), heard: Heard::Whole }]);
    }
}
