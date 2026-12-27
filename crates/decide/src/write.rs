//! "write …" (Toby, 16 Nov 12:44-12:47): a spoken line that opens with the command word puts the rest of the line at the
//! caret of whatever has focus, at once, with no agent turn and no target chosen or inspected ("I select the field and
//! you just blindly paste in… One quick command, just send it."). This module only reads the line; the app pastes
//! (`heimdall_computer::caret`).
//!
//! The line must open with the command word ("write", Polish "napisz"), or with the assistant's name as an address
//! ("Heimdall, write …", "Hey Heimdall, napisz …"); "write" later in a sentence is talk, not the command. The text
//! keeps his punctuation and casing as transcribed. A separate last word "send" ("wyślij") presses Return after it.
use crate::names::Names;

/// The words that open the command.
pub const COMMAND_WORDS: [&str; 2] = ["write", "napisz"];
/// A separate last word that presses Return after the text.
pub const SEND_WORDS: [&str; 2] = ["send", "wyślij"];
/// A request for the agent to compose, not text to put down: "write me an email…", "write a reply…", "napisz mi…",
/// "write to him that…" (review, night 16-17 Nov). Such a line goes to the agent as speech. After "write:" (a colon or
/// comma) it is dictation again.
const FOR_THE_AGENT: &[&str] = &["me", "a", "an", "us", "to", "mi", "nam", "do"];
/// Words that make a last "send" part of the sentence ("I'll send", "can you send", "żeby wysłać").
const SEND_IN_SENTENCE: &[&str] = &[
    "will", "ill", "can", "could", "to", "please", "would", "should", "shall", "gonna", "lets", "must", "may", "might",
    "cant", "wont", "dont", "not", "mogę", "możesz", "może", "żeby", "aby", "by", "chcę", "chce",
    "proszę", "musisz", "muszę", "nie", "zaraz", "będę", "mam", "trzeba",
];
/// Words that may come before the name ("Hey Heimdall, write …") or between it and the command ("Heimdall, please write").
const LEADS: &[&str] = &["hey", "hi", "hello", "ok", "okay", "yo", "please", "proszę", "hej"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteCommand {
    /// What goes at the caret, as he said it.
    pub text: String,
    /// Return after the text.
    pub send: bool,
}

/// `write_command_for` with the names in use.
pub fn write_command(line: &str) -> Option<WriteCommand> {
    write_command_for(&crate::names::current(), line)
}

/// The write command in `line`, if the line is one.
pub fn write_command_for(n: &Names, line: &str) -> Option<WriteCommand> {
    let tokens = spans(line);
    let lower: Vec<String> = tokens.iter().map(|(_, t)| bare(t)).collect();
    let mut i = 0;
    let skip_leads = |mut i: usize| {
        while lower.get(i).is_some_and(|w| LEADS.contains(&w.as_str())) {
            i += 1;
        }
        i
    };
    if !lower.first().is_some_and(|w| COMMAND_WORDS.contains(&w.as_str())) {
        // Only an address by name may come first: leads, the name, leads.
        i = skip_leads(i);
        let name = name_at(n, &tokens, &lower, i)?;
        i = skip_leads(i + name);
    }
    if !lower.get(i).is_some_and(|w| COMMAND_WORDS.contains(&w.as_str())) {
        return None;
    }
    let (at, word) = tokens[i];
    let set_off = word.ends_with([',', ':', ';', '-', '–', '—']);
    if !set_off && lower.get(i + 1).is_some_and(|w| FOR_THE_AGENT.contains(&w.as_str())) {
        return None;
    }
    let rest = &line[at + word.len()..];
    let mut text = rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | ';' | '-' | '–' | '—')).trim_end();
    let mut send = false;
    let words = spans(text);
    if let [.., (before_at, before), (last_at, last)] = words.as_slice() {
        if SEND_WORDS.contains(&bare(last).as_str()) {
            let lower: Vec<String> = words.iter().map(|(_, t)| bare(t)).collect();
            let n = lower.len();
            // "…, send" / "…. Send.": set off by punctuation, and not "I'll, send".
            let set_off = before.trim_end_matches(['"', '\'', '’', '”', ')']).ends_with([',', '.', ';', ':', '!', '?', '-', '–', '—'])
                && !SEND_IN_SENTENCE.contains(&lower[n - 2].as_str());
            // "… and send" / "… i wyślij", unless a modal just before makes it a sentence ("I'll read it and send").
            let joined = matches!((lower[n - 2].as_str(), lower[n - 1].as_str()), ("and", "send") | ("i", "wyślij"))
                && n >= 3
                && !lower[n.saturating_sub(5)..n - 2].iter().any(|w| SEND_IN_SENTENCE.contains(&w.as_str()));
            let cut = if set_off { Some(*last_at) } else if joined { Some(*before_at) } else { None };
            if let Some(cut) = cut {
                send = true;
                text = text[..cut].trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':' | '-' | '–' | '—'));
            }
        }
    }
    (!text.is_empty()).then(|| WriteCommand { text: text.to_owned(), send })
}

/// How many tokens the assistant's name takes at `i` (a single token the wake spotter reads as the name, or a
/// several-word name).
fn name_at(n: &Names, tokens: &[(usize, &str)], bare: &[String], i: usize) -> Option<usize> {
    let token = tokens.get(i)?.1;
    // The spotter's own reading, the name's misspellings included: one token said as an address.
    let one = bare[i].chars().any(char::is_alphabetic) && crate::send::addressed_by_name_for(n, &format!("{token} x"));
    if one && !COMMAND_WORDS.contains(&bare[i].as_str()) && !LEADS.contains(&bare[i].as_str()) {
        return Some(1);
    }
    n.phrase_at(bare, i)
}

/// Whitespace-separated tokens with their byte offsets.
fn spans(s: &str) -> Vec<(usize, &str)> {
    let mut out = vec![];
    let mut start = None;
    for (at, c) in s.char_indices() {
        match (c.is_whitespace(), start) {
            (false, None) => start = Some(at),
            (true, Some(from)) => {
                out.push((from, &s[from..at]));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        out.push((from, &s[from..]));
    }
    out
}

fn bare(token: &str) -> String {
    token.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(line: &str) -> Option<(String, bool)> {
        write_command_for(&Names::default(), line).map(|c| (c.text, c.send))
    }
    fn some(text: &str, send: bool) -> Option<(String, bool)> {
        Some((text.into(), send))
    }

    #[test]
    fn opens_with_the_command_word_in_english_and_polish() {
        assert_eq!(w("write Hello there, how are you?"), some("Hello there, how are you?", false));
        assert_eq!(w("Write: See you at 5."), some("See you at 5.", false));
        assert_eq!(w("napisz Cześć, będę za pięć minut."), some("Cześć, będę za pięć minut.", false));
        assert_eq!(w("Napisz, zaraz wracam"), some("zaraz wracam", false));
        assert_eq!(w("write: a few words"), some("a few words", false), "after a colon it is dictation");
    }

    #[test]
    fn the_name_may_address_it_first() {
        assert_eq!(w("Heimdall, write I'm on my way."), some("I'm on my way.", false));
        assert_eq!(w("Hey Heimdall, write lol"), some("lol", false));
        assert_eq!(w("Heimdall please write ok"), some("ok", false));
        assert_eq!(w("Heimdal, napisz dzięki"), some("dzięki", false));
        assert_eq!(w("Hemdall write thanks"), some("thanks", false), "a known misspelling of the name");
        let ivy = Names::new("Ivy", "Evelyn");
        assert_eq!(write_command_for(&ivy, "Ivy, write hi").map(|c| c.text), Some("hi".into()));
        assert_eq!(write_command_for(&ivy, "Heimdall, write hi"), None, "another assistant's name is not an address");
        let bean = Names::new("Mister Bean", "Evelyn");
        assert_eq!(write_command_for(&bean, "Mister Bean, write hi").map(|c| c.text), Some("hi".into()));
    }

    #[test]
    fn a_separate_last_send_presses_return() {
        assert_eq!(w("write see you tomorrow and send"), some("see you tomorrow", true));
        assert_eq!(w("write See you tomorrow. Send."), some("See you tomorrow.", true));
        assert_eq!(w("Heimdall, write on my way, send"), some("on my way", true));
        assert_eq!(w("napisz dobranoc i wyślij"), some("dobranoc", true));
        assert_eq!(w("napisz dobranoc, Wyślij."), some("dobranoc", true));
        // "send" inside the text, or joined to a word, is text.
        assert_eq!(w("write I will send it later"), some("I will send it later", false));
        assert_eq!(w("write resend"), some("resend", false));
        assert_eq!(w("write send"), some("send", false), "the word alone is the text");
        // Review, night 16-17 Nov: a last "send" in the sentence is text, and presses nothing.
        for (line, text) in [
            ("write I'll send", "I'll send"),
            ("write can you send", "can you send"),
            ("write see you tomorrow send", "see you tomorrow send"),
            ("write I'll read it and send", "I'll read it and send"),
            ("write OK I will, send", "OK I will, send"),
            ("write you need to send", "you need to send"),
            ("napisz mogę wyślij", "mogę wyślij"),
            ("napisz żeby wyślij", "żeby wyślij"),
            ("napisz zaraz to zrobię i wyślij", "zaraz to zrobię i wyślij"),
        ] {
            assert_eq!(w(line), some(text, false), "{line}");
        }
    }

    #[test]
    fn write_elsewhere_in_a_line_is_talk() {
        for line in [
            "I want to write a letter",
            "can you write that down",
            "Heimdall can you write hello",
            "okay write hello",
            "the writer said hello",
            "writes hello",
            "write",
            "Heimdall, write",
            "Heimdall write send",
            "",
            "Heimdall is going to write it",
            // Review, night 16-17 Nov: asks for the agent to compose go to the agent.
            "write me an email to Anna about tomorrow",
            "write a short reply saying yes",
            "write an apology",
            "write to him that I'm late",
            "Heimdall, write me a haiku",
            "napisz mi maila do szefa",
            "napisz do niego że się spóźnię",
        ] {
            assert_eq!(w(line).filter(|(t, _)| t != "send"), None, "{line}");
        }
    }
}
