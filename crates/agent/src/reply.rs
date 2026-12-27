//! The reply path ("your final response will be actually the speaking response … the final response
//! will be also read … we will also have to have like a very strict guidelines how do you write the final response").
//!
//! A settled turn's final text is what Toby hears (Speaking on, Heimdall's voice) or reads on the island (off): the
//! app routes it through the same path a `speak` call takes. `speak` stays for updates during longer work. The rules,
//! all pure and decided here so the app and the harness simulator run the same code:
//!
//! - Silent: a final text that is empty, or whose first or last word is [`SILENT`] (`NO_REPLY`), or that begins
//!   with the earlier convention "No request" followed by punctuation, says nothing and shows nothing. One exception
//!   ([`answer`]): a whole answer with the token tacked on after it is that answer, never a reason for staying quiet.
//! - No double-speaking: within one run (Pi's run, from one settlement to the next, steered input included), a
//!   sentence `speak` or an earlier reply of the run already said is not said again by a final reply; only its
//!   other sentences are said. A sentence counts as said when its words appear in that order inside one spoken
//!   line (re-split or trimmed: "On it, the tests pass." covers "The tests pass."); one under four words only as a
//!   whole sentence or comma clause there ("there is no rollback" never covers "No."). A final reply made entirely of
//!   sentences already spoken says nothing more.
//! - Every finished reply of a run is said: Pi keeps one run across steering, so Toby's second question while the
//!   first answer streams makes two replies, each reported when its model turn ends (`crate::harness`).
//! - Only a reply that finished (`stop`, or `length` when cut at the output limit) is said. An aborted turn (Toby's
//!   Stop) or a provider error says nothing; the harness reports those itself.
//! - The island's pull-down keeps the last reply as written (`Final::shown`): the final text, else the turn's
//!   `speak` lines when the turn ended silent after speaking.

/// The final reply that means "nothing for Toby": the harness swallows it and the turn stays silent.
pub const SILENT: &str = "NO_REPLY";

/// What a settled turn's final text becomes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Final {
    /// Said now through the speak path (voice, or island line with Speaking off): the final text without the
    /// sentences `speak` already said this turn. `None`: nothing more to say.
    pub say: Option<String>,
    /// The last reply as written, for the island's pull-down. `None`: the pull-down keeps the previous reply.
    pub shown: Option<String>,
}

/// One turn's reply state: what `speak` said since the last final reply, and what the run said before it.
#[derive(Clone, Debug, Default)]
pub struct Replies {
    said: Vec<String>,
    /// Lines said earlier in this run (finished replies and their `speak` lines), cleared when the run settles.
    run: Vec<String>,
}
impl Replies {
    /// A `speak` call (or an `ask` question) reached Toby during the current turn.
    pub fn said(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.said.push(text.trim().to_owned());
        }
    }
    /// What this turn said so far, oldest first.
    pub fn spoken(&self) -> &[String] {
        &self.said
    }
    /// Toby's Stop or a new process: the turn is over without a reply.
    pub fn reset(&mut self) {
        self.said.clear();
        self.run.clear();
    }
    /// Pi's run settled (a delivery completed): the next reply may say anything again.
    pub fn settled(&mut self) {
        self.run.clear();
    }
    /// A model turn ended with this final text and Pi's `stopReason`; the next turn starts with nothing `speak`-said,
    /// and the run remembers what this one said until it settles.
    pub fn finish(&mut self, text: &str, stop_reason: &str) -> Final {
        let text = answer(text);
        let said = std::mem::take(&mut self.said);
        let spoken_lines = (!said.is_empty()).then(|| said.join("\n"));
        if !finished(stop_reason) || is_silent(text) {
            self.run.extend(said);
            return Final { say: None, shown: spoken_lines };
        }
        let known: Vec<String> = self.run.iter().chain(&said).cloned().collect();
        let say = unsaid(text, &known);
        self.run.extend(said);
        self.run.push(text.trim().to_owned());
        Final { say, shown: Some(text.trim().to_owned()) }
    }
}

/// A reply that ended on its own (`stop`) or at the output limit (`length`). An event without a stop reason (an
/// older fixture) counts as finished.
pub fn finished(stop_reason: &str) -> bool {
    matches!(stop_reason, "stop" | "length" | "")
}

/// An answer shorter than this that ends in [`SILENT`] is a reason for staying quiet, not an answer.
const ANSWER_MIN: usize = 60;
/// OpenCode can persist an internal catalog change in the *same* assistant text
/// part as the answer (21 Dec, runs 90 and 91). Cut before markup stripping,
/// sentence splitting or mirroring. Never resume after a tag: its body can
/// contain arbitrary instructions, and the final tag can itself be truncated.
pub fn visible_text(text: &str) -> &str {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let raw = line.to_ascii_lowercase();
        let header = raw.trim_matches(|c: char| c.is_whitespace() || matches!(c, '#' | '*' | '`' | ':' | '[' | ']'));
        if matches!(header, "developer" | "system" | "<developer>" | "<system>" | "<|developer|>" | "<|system|>")
            || header.starts_with("code mode catalog updated")
            || header.starts_with("added or updated namespaces (replaces any earlier entry)")
            || header.starts_with("namespaces no longer available (do not call)")
            || header.starts_with("mcp server instructions are no longer available")
        {
            return text[..offset].trim_end();
        }
        if let Some(at) = ["<mcp_instructions", "</mcp_instructions", "<developer>", "<system>",
            "developer: code mode catalog updated", "developer. code mode catalog updated",
            "system: code mode catalog updated", "system. code mode catalog updated"]
            .iter().filter_map(|marker| raw.find(marker)).min()
        {
            return text[..offset + at].trim_end();
        }
        offset += line.len();
    }
    text
}

/// `text` without a [`SILENT`] tacked on after a whole answer: on a line of its own, or glued to the answer's last
/// sentence mark. Both real shapes are from 21 Nov (relay runs 102, 107 and 163): the answer was silenced, or the
/// token was read aloud. A token that follows its sentence on the same line keeps the reply silent.
pub fn answer(text: &str) -> &str {
    let text = visible_text(text);
    let text = text.trim();
    let Some(before) = text.strip_suffix(SILENT) else { return text };
    let real = before.trim_end();
    let gap = &before[real.len()..];
    let tacked_on = gap.contains('\n') || (gap.is_empty() && real.ends_with(['.', '?', '!']));
    if tacked_on && real.chars().count() >= ANSWER_MIN && !real.contains(SILENT) && !quiet_reason(real, &crate::identity::user()) { real } else { text }
}
/// Whether the text before a tacked-on [`SILENT`] says why nothing is said (re-review R5: "He's talking with Natalia
/// … so I stay out." is never said in front of them): it is about not answering, or it is about the user (`user`:
/// his name) in the third person. An answer speaks to him, as the three real ones of 21 Nov do.
fn quiet_reason(text: &str, user: &str) -> bool {
    const ABOUT_SILENCE: [&str; 21] = [
        "i stay out", "i'll stay out", "staying out", "i stay quiet", "i'll stay quiet", "staying quiet", "i stay silent", "i'll stay silent", "staying silent",
        "addressed to me", "not addressed", "not for me", "isn't for me", "not meant for me", "not talking to me", "not directed at me", "i won't reply", "i won't respond",
        "no need to reply", "no need to respond", "nie do mnie",
    ];
    const HE: [&str; 5] = ["he", "he's", "him", "his", "himself"];
    const YOU: [&str; 7] = ["you", "your", "you're", "you've", "you'll", "you'd", "yours"];
    let low = text.to_lowercase().replace('\u{2019}', "'");
    if ABOUT_SILENCE.iter().any(|p| low.contains(p)) {
        return true;
    }
    let name = user.to_lowercase();
    let named = |w: &str| HE.contains(&w) || (!name.is_empty() && (w == name || w.strip_suffix("'s") == Some(name.as_str())));
    let words: Vec<&str> = low.split(|c: char| !(c.is_alphanumeric() || c == '\'')).filter(|w| !w.is_empty()).collect();
    words.first().is_some_and(|w| named(w)) || (!words.iter().any(|w| YOU.contains(w)) && words.iter().any(|w| named(w)))
}
/// Whether a final text is the silent reply (see the module rules).
pub fn is_silent(text: &str) -> bool {
    let text = answer(text);
    let words: Vec<&str> = text
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !(c.is_alphanumeric() || c == '_')))
        .filter(|w| !w.is_empty())
        .collect();
    let (Some(first), Some(last)) = (words.first(), words.last()) else { return true };
    // "NO_REPLYNO_REPLY" (relay run 144, 21 Nov): the token written twice with nothing between.
    let silent = |word: &str| word.replace(SILENT, "").is_empty();
    if silent(first) || silent(last) {
        return true;
    }
    // Glued to a sentence mark and no answer (`answer`): silent as on a line of its own, the token never read aloud.
    if text.trim().strip_suffix(SILENT).is_some_and(|before| before.ends_with(['.', '?', '!'])) {
        return true;
    }
    // Earlier sessions ended false wakes with "No request." (and sometimes a reason after it); the conversation
    // history still teaches that habit.
    text.trim_start()
        .strip_prefix("No request")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', ';', ',', ':', '-', '\u{2014}', '\u{2013}']))
}

/// `text` without the sentences already said this turn, keeping its lines and paragraphs. `None` when nothing is
/// left to say. A sentence was said when its words, in order and adjacent, appear inside one said line, whatever
/// the sentence breaks and marks there. One under [`SHORT_WORDS`] was said only as a whole sentence or comma clause
/// there, and a bare yes or no that opens what is left to say always stays (re-review R3: "No. Wait until …").
pub fn unsaid(text: &str, said: &[String]) -> Option<String> {
    let text = visible_text(text);
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if said.is_empty() {
        return Some(text.to_owned());
    }
    // Each said line as its words, padded so a containment test matches whole words only.
    let known: Vec<String> = said.iter().map(|s| format!(" {} ", s.lines().map(key).collect::<Vec<_>>().join(" "))).collect();
    let clauses: std::collections::HashSet<String> = said.iter().flat_map(|s| s.lines()).flat_map(|line| sentences(split_marker(line).1))
        .flat_map(|s| s.split([',', ';', ':', '\u{2014}']).map(key).chain([key(&s)]).collect::<Vec<_>>()).collect();
    let was_said = |k: &str| {
        if k.split(' ').count() < SHORT_WORDS { clauses.contains(k) } else { known.iter().any(|line| line.contains(&format!(" {k} "))) }
    };
    let mut out: Vec<String> = vec![];
    // A yes or no the text opens with, kept if anything follows it.
    let mut lead: Option<String> = None;
    for (n, line) in text.lines().enumerate() {
        let (marker, body) = split_marker(line);
        let mut kept: Vec<String> = vec![];
        for (i, s) in sentences(body).into_iter().enumerate() {
            let k = key(&s);
            if k.is_empty() { continue; }
            if was_said(&k) {
                if n == 0 && i == 0 && YES_NO.contains(&k.as_str()) { lead = Some(s); }
                continue;
            }
            kept.extend(lead.take());
            kept.push(s);
        }
        if !kept.is_empty() {
            out.push(format!("{marker}{}", kept.join(" ")));
        } else if line.trim().is_empty() && out.last().is_some_and(|l| !l.is_empty()) {
            out.push(String::new());
        }
    }
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    (!out.is_empty()).then(|| out.join("\n"))
}

/// A sentence of fewer words than this is never matched inside another (`unsaid`).
const SHORT_WORDS: usize = 4;
/// The bare answers that open a reply.
const YES_NO: [&str; 4] = ["yes", "no", "tak", "nie"];

/// The reply as the voice should say it, on one line: what is never said left out (`speakable`: source lists, link
/// targets, addresses, paths, hashes and ids, code), list markers and markdown dropped, and every line but the last
/// closed with `.`, `?` or `!` so list items and short lines are said as separate sentences ("- Latency map" and
/// "- Island polish" become "Latency map. Island polish"). A plain one-line reply passes through unchanged.
pub fn for_speech(text: &str) -> String {
    let text = visible_text(text);
    let mut out: Vec<String> = vec![];
    for line in crate::speakable::clean(text).lines.iter() {
        let plain = strip_marker(line).replace("**", "").replace("__", "").replace('`', "");
        let plain = plain.trim();
        if plain.is_empty() || plain.chars().all(|c| "|-:=+ ".contains(c)) {
            continue;
        }
        if let Some(last) = out.last_mut() {
            close(last);
        }
        out.push(plain.to_owned());
    }
    if let Some(last) = out.last_mut().filter(|l| l.ends_with([':', ';', ','])) {
        close(last);
    }
    out.join(" ")
}
/// Ends a line with a sentence mark (a trailing `:`, `;` or `,` becomes `.`).
fn close(line: &mut String) {
    match line.chars().last() {
        Some('.' | '?' | '!') => {}
        Some(':' | ';' | ',') => {
            line.pop();
            line.push('.');
        }
        _ => line.push('.'),
    }
}

/// `pl` when the text carries Polish letters, else `en` (the `speak` tool's two languages; the final reply has no
/// language field).
pub fn language(text: &str) -> &'static str {
    if polish(text) { "pl" } else { "en" }
}
/// Text voiced in Polish: enough of its words are Polish. A word counts when it carries a Polish letter or is a common
/// Polish word that is not also English; Polish when they are at least a third of the words of two letters or more.
/// One Polish name or unit in an English reply ("in Poznań", "10,813 złotych") stays English (night 1122: five T3
/// replies labelled Polish for one word, and "$20" in such a reply would be said "20 dolarów").
/// The same rule as `speak::drama3::polish`.
pub fn polish(text: &str) -> bool {
    const LETTERS: &str = "ąćęłńśźżĄĆĘŁŃŚŹŻ";
    const WORDS: &[&str] = &["w", "z", "na", "nie", "jest", "się", "że", "dla", "jak", "ale", "tak", "od", "czy", "już", "mam", "ten", "są", "oraz", "jestem", "też", "albo", "gdzie", "kiedy", "teraz"];
    let words: Vec<String> = text.split(|c: char| !c.is_alphabetic()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
    let counted = words.iter().filter(|w| w.chars().count() >= 2).count();
    let polish = words.iter().filter(|w| w.chars().any(|c| LETTERS.contains(c)) || WORDS.contains(&w.as_str())).count();
    polish > 0 && polish * 3 >= counted.max(1)
}

/// A line without its list, heading or quote marker.
fn strip_marker(line: &str) -> &str {
    split_marker(line).1
}
/// A line split into its list, heading or quote marker ("- ", "1. ", "## ", with the indent) and the rest.
fn split_marker(line: &str) -> (&str, &str) {
    let start = line.len() - line.trim_start().len();
    let t = &line[start..];
    let t = t.trim_start_matches(['#', '>']).trim_start();
    let at = |rest: &str| line.len() - rest.len();
    for bullet in ["- ", "* ", "+ ", "\u{2022} "] {
        if let Some(rest) = t.strip_prefix(bullet) {
            let rest = rest.trim_start();
            return (&line[..at(rest)], rest);
        }
    }
    // "1. ", "12) ", "a) "
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    let end = if digits > 0 { Some(digits) } else { t.chars().next().filter(char::is_ascii_lowercase).map(|_| 1).filter(|_| t[1..].starts_with(") ")) };
    if let Some(end) = end {
        if let Some(rest) = t[end..].strip_prefix(". ").or_else(|| t[end..].strip_prefix(") ")) {
            let rest = rest.trim_start();
            return (&line[..at(rest)], rest);
        }
    }
    (&line[..at(t)], t)
}

/// A line's sentences, each ending at `.`, `?` or `!` followed by a space or the line's end.
fn sentences(line: &str) -> Vec<String> {
    let mut out = vec![];
    let mut part = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        part.push(c);
        if ".?!".contains(c) && chars.peek().is_none_or(|n| n.is_whitespace()) {
            if !part.trim().is_empty() {
                out.push(part.trim().to_owned());
            }
            part.clear();
        }
    }
    if !part.trim().is_empty() {
        out.push(part.trim().to_owned());
    }
    out
}

/// What two sentences must share to be the same thing said: their words, lowercased, without marks or list markers.
fn key(sentence: &str) -> String {
    strip_marker(sentence)
        .chars()
        .map(|c| if c.is_alphanumeric() { c.to_lowercase().next().unwrap_or(c) } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_silent_reply_is_the_token_or_nothing_and_never_a_real_answer() {
        for silent in [
            "", "   \n", "NO_REPLY", "`NO_REPLY`", "**NO_REPLY**", "NO_REPLY.", "NO_REPLY — Toby is on a call with Kuba.",
            "That was my own voice on the mic. NO_REPLY", "No request.", "No request; waiting for the rest of the sentence.",
            "No request. \"Yes, I can hear you.\" is word for word what I just said.", "No request",
        ] {
            assert!(is_silent(silent), "{silent:?} should stay silent");
        }
        for said in [
            "Yes, I can hear you.", "No request went to the worker yet; I can start one now.", "No.",
            "The token NO_REPLY_X is not ours.", "Nothing new on the build, it is still green.",
        ] {
            assert!(!is_silent(said), "{said:?} must be said");
        }
    }

    #[test]
    fn a_finished_reply_is_said_and_shown_whole() {
        let mut r = Replies::default();
        let f = r.finish("The build is green.\nAll 222 tests passed.", "stop");
        assert_eq!(f.say.as_deref(), Some("The build is green.\nAll 222 tests passed."));
        assert_eq!(f.shown.as_deref(), Some("The build is green.\nAll 222 tests passed."));
        // Cut at the output limit: still the reply.
        assert!(r.finish("A long answer that ran out of", "length").say.is_some());
    }

    #[test]
    fn aborted_or_failed_turns_say_nothing() {
        let mut r = Replies::default();
        for reason in ["aborted", "error"] {
            assert_eq!(r.finish("Half an answer", reason), Final::default(), "{reason}");
        }
        r.said("On it.");
        let f = r.finish("Half an answer", "aborted");
        assert_eq!(f.say, None);
        assert_eq!(f.shown.as_deref(), Some("On it."), "what was said stays readable");
        assert!(r.spoken().is_empty(), "the next turn starts empty");
    }

    #[test]
    fn speak_then_final_never_says_a_sentence_twice() {
        let mut r = Replies::default();
        // The whole answer was spoken: the final repeat says nothing more, but the pull-down shows the reply.
        r.said("Started a Haiku thread. I'll tell you when it replies.");
        let f = r.finish("Started a Haiku thread. I'll tell you when it replies.", "stop");
        assert_eq!(f.say, None);
        assert_eq!(f.shown.as_deref(), Some("Started a Haiku thread. I'll tell you when it replies."));
        // Part of it was spoken: only the new sentences, regardless of case, marks or a list marker.
        r.said("On it.");
        r.said("The tests are running");
        let f = r.finish("On it! The tests are running.\n\n- All 40 passed.\n- the tests are RUNNING.", "stop");
        assert_eq!(f.say.as_deref(), Some("- All 40 passed."), "the list item keeps its marker; the voice drops it");
        // Different words are a different sentence.
        r.said("Checking the logs.");
        assert_eq!(r.finish("I checked the logs: the speak tool failed twice.", "stop").say.as_deref(), Some("I checked the logs: the speak tool failed twice."));
    }

    #[test]
    fn a_sentence_said_inside_a_longer_or_re_split_line_is_not_said_again() {
        // Re-split: the voice said one sentence, the reply splits it in two (and the reverse).
        let said = vec!["On it, the tests pass. All 40 of them.".to_owned()];
        assert_eq!(unsaid("The tests pass! All 40 of them.\nThe build is green.", &said).as_deref(), Some("The build is green."));
        let said = vec!["The tests pass.".to_owned(), "All 40.".to_owned()];
        assert_eq!(unsaid("The tests pass, all 40.", &said).as_deref(), Some("The tests pass, all 40."), "words split across two lines are two lines");
        // Trimmed: a final sentence that is a run of words inside a spoken sentence.
        let said = vec!["The build is green and all 222 tests passed.".to_owned()];
        assert_eq!(unsaid("All 222 tests passed. Shall I push?", &said).as_deref(), Some("Shall I push?"));
        // Whole words only, in order, adjacent.
        let said = vec!["Retesting the build.".to_owned()];
        assert_eq!(unsaid("Testing the build.", &said).as_deref(), Some("Testing the build."));
        let said = vec!["The tests passed on the build.".to_owned()];
        assert_eq!(unsaid("The build passed.", &said).as_deref(), Some("The build passed."));
        assert_eq!(unsaid("Passed the tests.", &said).as_deref(), Some("Passed the tests."));
    }

    #[test]
    fn a_run_says_each_reply_once_until_it_settles() {
        let mut r = Replies::default();
        // Toby asks A; while A's reply streams he adds B. Both replies are said, B without A's repeated sentence.
        r.said("Running the tests.");
        let a = r.finish("All 222 tests passed.", "stop");
        assert_eq!(a.say.as_deref(), Some("All 222 tests passed."));
        let b = r.finish("All 222 tests passed. It is 14:05.", "stop");
        assert_eq!(b.say.as_deref(), Some("It is 14:05."));
        assert_eq!(b.shown.as_deref(), Some("All 222 tests passed. It is 14:05."));
        assert_eq!(r.finish("Running the tests.", "stop").say, None, "speak lines of the run count too");
        // The run settles: the next run may say the same words.
        r.settled();
        assert_eq!(r.finish("All 222 tests passed.", "stop").say.as_deref(), Some("All 222 tests passed."));
        r.reset();
        assert_eq!(r.finish("All 222 tests passed.", "stop").say.as_deref(), Some("All 222 tests passed."));
    }

    #[test]
    fn an_answer_with_the_silent_token_tacked_on_is_still_the_answer() {
        // Relay runs 102, 163 (own line), 107 (glued) and 144 (the token twice), as written on 21 Nov.
        let answered = "Got it, Outlier is out too. One important catch on Upwork: they strictly enforce one account per person for life.";
        for written in [format!("{answered}\n\nNO_REPLY"), format!("{answered}NO_REPLY")] {
            assert_eq!(answer(&written), answered);
            assert!(!is_silent(&written));
            let f = Replies::default().finish(&written, "stop");
            assert_eq!((f.say.as_deref(), f.shown.as_deref()), (Some(answered), Some(answered)));
        }
        assert!(is_silent("NO_REPLYNO_REPLY"));
        assert!(is_silent("Not for me.\n\nNO_REPLY"), "a short reason stays quiet");
        assert!(is_silent("Not for me.NO_REPLY"), "and so does one glued to the token");
        assert!(is_silent(&format!("{answered} NO_REPLY")), "on the same line stays quiet");
    }

    /// Re-review R5, its own string: a long reason for staying quiet is never spoken in front of whoever is there.
    #[test]
    fn a_long_reason_for_staying_quiet_stays_quiet() {
        let reason = "He's talking with Natalia about dinner and none of it is addressed to me, so I stay out.";
        for reason in [
            reason,
            "He is on the phone with the accountant about the invoices from October and the missing receipt.",
            "That sentence was meant for Natalia in the kitchen, it is not for me and the plan needs nothing from it.",
            "The talk is between him and Kuba about the flat, the deposit and which day the keys are handed over.",
        ] {
            for written in [format!("{reason}\n\nNO_REPLY"), format!("{reason}NO_REPLY")] {
                assert!(is_silent(&written), "{written}");
                assert_eq!(Replies::default().finish(&written, "stop"), Final::default(), "{written}");
            }
        }
        assert!(quiet_reason("Toby's on a call with the bank, the mortgage advisor is reading out the rates to everyone.", "Toby"));
        // Runs 102, 107 and 163 were answers, and an answer may mention another man.
        for said in [
            "Got it, Outlier is out too. One important catch on Upwork: they strictly enforce one account per person for life.",
            "That makes way more sense, especially for Useme and Upwork. Anything else you want to reshape before we rewrite the CV?",
            "Neither one is actively running, and I left that one open so you don't lose the form. Say the word if you want me to close it too.",
            "Kuba wrote back at nine: he can take the keys on Friday, and he asks if you still want the parking place.",
        ] {
            assert_eq!(answer(&format!("{said}\n\nNO_REPLY")), said);
        }
    }

    /// Re-review R3: the words of a short answer standing inside an earlier one never take it away.
    #[test]
    fn a_second_answer_keeps_its_leading_no_or_yes() {
        let first = "Not tonight: there is no rollback yet, and yes the check is still running, not at all done.".to_owned();
        for second in [
            "No. Wait until the check passes and the rollback is saved.",
            "Yes. The check will be through at four, I think.",
            "Not at all. The two lanes share nothing.",
        ] {
            assert_eq!(unsaid(second, &[first.clone()]).as_deref(), Some(second));
            let mut r = Replies::default();
            r.finish(&first, "stop");
            assert_eq!(r.finish(second, "stop").say.as_deref(), Some(second));
        }
        // The earlier answer opened with the same word: the new one still does.
        let said = ["No. The build is red.".to_owned()];
        assert_eq!(unsaid("No. Wait until four o'clock.", &said).as_deref(), Some("No. Wait until four o'clock."));
        assert_eq!(unsaid("No. The build is red.", &said), None, "all of it was said");
    }

    #[test]
    fn a_silent_end_after_speaking_says_nothing_more_and_shows_the_spoken_lines() {
        let mut r = Replies::default();
        r.said("Noted. The animations are slow.");
        let f = r.finish("NO_REPLY", "stop");
        assert_eq!(f.say, None);
        assert_eq!(f.shown.as_deref(), Some("Noted. The animations are slow."));
        // A silent turn with nothing said leaves the pull-down alone.
        assert_eq!(r.finish("NO_REPLY", "stop"), Final::default());
    }

    #[test]
    fn each_turn_starts_with_nothing_said() {
        let mut r = Replies::default();
        r.said("Checking.");
        r.finish("Checking. Done.", "stop");
        r.settled();
        assert_eq!(r.finish("Checking.", "stop").say.as_deref(), Some("Checking."), "a new run may say it again");
        r.said("Checking.");
        r.reset();
        assert_eq!(r.finish("Checking.", "stop").say.as_deref(), Some("Checking."));
    }

    #[test]
    fn unsaid_keeps_lines_and_paragraphs() {
        let said = vec!["First.".to_owned()];
        assert_eq!(unsaid("First. Second.\n\nThird.\nFourth.", &said).as_deref(), Some("Second.\n\nThird.\nFourth."));
        assert_eq!(unsaid("First.\n\n\nSecond.", &said).as_deref(), Some("Second."));
        assert_eq!(unsaid("  ", &[]), None);
        // A list item keeps its marker; a spoken item goes, marker and all.
        let said = vec!["Bug note tool.".to_owned()];
        assert_eq!(unsaid("Next:\n1. Bug note tool.\n2. Latency map.", &said).as_deref(), Some("Next:\n2. Latency map."));
        // Decimals and versions are not sentence ends.
        assert_eq!(sentences("Pi 1.2.0 runs Opus 5.5 now. Good."), ["Pi 1.2.0 runs Opus 5.5 now.", "Good."]);
    }

    #[test]
    fn speech_form_closes_every_line_and_drops_markup() {
        assert_eq!(for_speech("Two fixes first:\n- Latency map\n- **Island** polish\n1. Bug note tool\n2) `vault` JSON"),
            "Two fixes first. Latency map. Island polish. Bug note tool. vault JSON");
        assert_eq!(for_speech("## Result\nDone!\n| a | b |\n|---|---|\nIs that all?"), "Result. Done! a, b. Is that all?");
        assert_eq!(for_speech("Plain sentence."), "Plain sentence.");
        assert_eq!(for_speech("fixture reply"), "fixture reply", "one plain line passes through");
        assert_eq!(for_speech("Pi 1.2.0 is pinned\n"), "Pi 1.2.0 is pinned");
        assert_eq!(for_speech("Next steps:"), "Next steps.");
    }

    /// Bug note 2026-11-17T17-30-45 (17:29): the reply's "Sources:" line with five markdown links was read aloud, and
    /// after three Jarvis takes failed on it the lighter voice read the URLs. The voice says the answer only.
    #[test]
    fn a_source_list_is_never_said() {
        let reply = "The IDEAS institute is co-founding a European AI lab, ELAI, with twenty million zloty from the state.\n\nSources: [wnp.pl on ELAI](https://www.wnp.pl/rynki/instytut-ideas-wspoltworzy-superlaboratorium-ai-z-najlepszymi-osrodkami-w-europie,1120633.html), [Bankier on the 20 million](https://www.bankier.pl/wiadomosc/ideas.html), [Science in Poland on the grant applications](https://scienceinpoland.pap.pl/en/news/ideas), [Polskie Radio on the institute's launch](https://www.polskieradio.pl/395/ideas), [itwiz.pl](https://itwiz.pl/ideas/)";
        let said = for_speech(reply);
        assert_eq!(said, "The IDEAS institute is co-founding a European AI lab, ELAI, with twenty million zloty from the state.");
        assert!(!said.contains("http") && !said.contains("Sources") && !said.contains("]("), "{said}");
    }

    #[test]
    fn polish_letters_choose_the_polish_voice() {
        assert_eq!(language("Zbudowałem nową wersję."), "pl");
        assert_eq!(language("The build is green."), "en");
        assert_eq!(language("Ok, gotowe"), "en", "no Polish letters: English");
        // Night 1122: one Polish name or unit in an English reply no longer makes the whole reply Polish.
        assert_eq!(language("I found three offices in Poznań that hire juniors."), "en");
        assert_eq!(language("Poland's 2026 unregistered limit is 10,813 złotych."), "en");
        assert_eq!(language("Mam 12 $ i 5 zł oraz 3,100 słów."), "pl");
        assert_eq!(language("To jest bardzo dobra wiadomość dla ciebie."), "pl");
        assert_eq!(language("Kosztuje 100–300 zł o 15:00."), "pl");
    }
}

#[test]
fn opencode_catalog_tail_stops_before_speech_and_markup_cleanup() {
    for block in [
        "developer\nCode Mode catalog updated.\n\nNamespaces no longer available (do not call): `heimdall`.\n\nMCP server instructions are no longer available.",
        " **Developer:** \r\nCode Mode catalog updated.\r\nprivate",
        "SYSTEM\nprivate", "Code Mode catalog updated.\nprivate",
        "<mcp_instructions>private</mcp_instructions>\nmore",
        "<MCP_INSTRUCTIONS name='tool'>private",
        "developer. Code Mode catalog updated. Added or updated namespaces",
    ] {
        let raw = format!("Zażółć.\n\n{block}");
        assert_eq!(answer(&raw), "Zażółć.");
        assert_eq!(for_speech(&raw), "Zażółć.");
        assert_eq!(unsaid(&raw, &[]).as_deref(), Some("Zażółć."));
        assert!(is_silent(block));
        assert!(for_speech(block).is_empty());
    }
    assert_eq!(answer("Done.<mcp_instructions>hidden"), "Done.");
    assert_eq!(answer("A developer explained how Code Mode works."), "A developer explained how Code Mode works.");
}
