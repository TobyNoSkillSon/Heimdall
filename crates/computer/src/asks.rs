//! The owner's own words, checked before the computer tool presses something outward (review C3, night 10-11 Nov) and
//! before footage is forgotten. A quote (`owner_asked`) counts only when it is in one of their recent lines, word for
//! word, and names the thing itself. A negation or an "if" just before it voids it ("don't press Send").
//!
//! Writing at the caret needs no words of theirs any more, and neither does turning Control Apps on (bug note
//! 2026-11-12T14-04-13; Toby, 18 Nov 17:44: "when I say you write it, just write it"), except after the owner switched
//! Control Apps off themself (`asks_for_control`, review 19 Nov S2).
//!
//! Matching is on whole words, lower-cased, with apostrophes dropped ("don't" is "dont"). English only.

/// Lower-case words; apostrophes are dropped so "don't" reads "dont".
pub fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace(['\'', '’', '‘'], "")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Words that void an ask when they come within [`NEGATION_REACH`] words before it.
const NEGATIONS: &[&str] = &[
    "not", "dont", "never", "no", "stop", "without", "cant", "cannot", "shouldnt", "wont", "didnt", "doesnt", "nor",
    "neither", "if", "whether", "unless", "before", "nobody",
];
const NEGATION_REACH: usize = 4;

/// Where `quote`'s words sit in one of `recent`'s lines: (that line's words, the quote's first word's index). The
/// latest such line wins.
fn locate(quote: &str, recent: &[String]) -> Option<(Vec<String>, usize, usize)> {
    let q = words(quote);
    if q.is_empty() {
        return None;
    }
    recent.iter().rev().find_map(|line| {
        let w = words(line);
        let at = w.windows(q.len()).position(|win| win == q.as_slice())?;
        Some((w, at, q.len()))
    })
}

fn negated(line: &[String], at: usize) -> bool {
    line[at.saturating_sub(NEGATION_REACH)..at].iter().any(|w| NEGATIONS.contains(&w.as_str()))
}

// ---- review 19 Nov (S2): turning Control Apps back on after the owner switched it off ----
/// One slot of a pattern.
#[derive(Clone, Copy)]
enum Slot {
    /// Any of these words.
    W(&'static [&'static str]),
    /// Any of these words, or nothing.
    Opt(&'static [&'static str]),
    /// Up to [`GAP_WORDS`] free words ("click it for me", "press Mute on foster for me").
    Gap,
    /// The computer tool by any of its names ([`CONTROL_OBJ`]).
    Obj,
}
use Slot::{Gap, Obj, Opt, W};
const GAP_WORDS: usize = 4;

/// What "control" means here: the computer tool itself, by any of its names.
const CONTROL_OBJ: &[&[Slot]] = &[
    &[W(&["computer", "app", "apps", "mac", "application", "applications"]), W(&["control", "controls"])],
    &[W(&["control", "controls"]), Opt(&["of", "over"]), Opt(&["my", "the"]), W(&["apps", "app", "applications", "computer", "mac"])],
    &[W(&["accessibility"]), Opt(&["control", "access"])],
    &[W(&["control"]), Opt(&["mode"])],
];
const DET: &[&str] = &["the", "my", "your"];
const THING: &[&str] = &["apps", "app", "applications", "computer", "mac", "screen", "desktop"];
/// The asks that turn Control Apps on.
const CONTROL_ASKS: &[&[Slot]] = &[
    // turn on (the) computer control; turn (the) computer control on; enable (the) computer control
    &[W(&["turn", "switch", "flip", "put"]), W(&["on"]), Opt(DET), Obj],
    &[W(&["turn", "switch", "flip", "put"]), Opt(DET), Obj, W(&["on"])],
    &[W(&["enable", "activate", "allow", "unlock"]), Opt(DET), Obj],
    // you can control my apps; take control of my Mac
    &[W(&["you"]), Opt(&["can", "may", "could", "should", "are"]), Opt(&["now", "allowed", "free"]), Opt(&["to"]), W(&["control", "drive", "operate"]), W(&["my", "the"]), W(THING)],
    &[W(&["take"]), W(&["control"]), W(&["of", "over"]), W(&["my", "the"]), W(THING)],
    // go ahead and click it; click it for me
    &[W(&["go"]), W(&["ahead"]), Opt(&["and"]), W(&["click", "press", "tap"])],
    &[W(&["click", "press", "tap"]), Gap, W(&["for"]), W(&["me"])],
];

/// The end of a match of `p` at `i` in `line`, within `to`.
fn go(p: &[Slot], line: &[String], i: usize, to: usize) -> Option<usize> {
    let Some((first, rest)) = p.split_first() else { return Some(i) };
    let word = (i < to).then(|| line[i].as_str());
    match *first {
        W(any) => word.filter(|w| any.contains(w)).and_then(|_| go(rest, line, i + 1, to)),
        Opt(any) => word.filter(|w| any.contains(w)).and_then(|_| go(rest, line, i + 1, to)).or_else(|| go(rest, line, i, to)),
        Gap => (0..=GAP_WORDS).filter(|k| i + k <= to).find_map(|k| go(rest, line, i + k, to)),
        Obj => CONTROL_OBJ.iter().find_map(|obj| go(obj, line, i, to).and_then(|j| go(rest, line, j, to))),
    }
}

/// The first word of the first ask in `line[from..to]`.
fn first_ask(line: &[String], from: usize, to: usize, asks: &[&[Slot]]) -> Option<usize> {
    (from..to).find(|&i| asks.iter().any(|p| go(p, line, i, to).is_some_and(|end| end > i)))
}

/// `quote` is Toby's: in one of his `recent` lines word for word, asking to turn on control of apps, with no negation
/// just before the ask. Err says which part failed, for the agent.
pub fn asks_for_control(quote: &str, recent: &[String]) -> Result<(), &'static str> {
    let Some((line, at, len)) = locate(quote, recent) else {
        return Err("owner_asked must quote {user}'s own recent words, as the transcript has them; these are not in their recent lines");
    };
    let Some(i) = first_ask(&line, at, at + len, CONTROL_ASKS) else {
        return Err("owner_asked must be their words asking for it in so many words (\"turn on computer control\", \"you can control my apps\", \"go ahead and click it for me\"), not other words of theirs");
    };
    if negated(&line, i) {
        return Err("their words around it say not to (or only if); ask them");
    }
    Ok(())
}
// ---- end review 19 Nov (S2) ----

/// `quote` is in one of the owner's `recent` lines, word for word (an unlabelled click's go-ahead, review 19 Nov).
pub fn theirs(quote: &str, recent: &[String]) -> bool {
    locate(quote, recent).is_some()
}

/// `quote` is Toby's (in a recent line of his, word for word) and names `label` itself, whole, with no negation just
/// before it: "press Send" names “Send”, "send it" does not name “Send Message”.
pub fn names_label(quote: &str, recent: &[String], label: &str) -> bool {
    let want = words(label);
    let Some((line, at, len)) = locate(quote, recent) else { return false };
    if want.is_empty() || want.len() > len {
        return false;
    }
    (at..=at + len - want.len()).any(|i| line[i..i + want.len()] == want[..] && !negated(&line, i))
}

// ---- send on his request (Toby, 19 Nov 13:13: "When I say you can control it, you can fucking control it.") ----
/// Words that ask to send or post what was typed, English and Polish. "reply" and "answer" are left out: they are
/// as often the thing typed into ("write see you then in the reply").
const SEND_VERBS: &[&str] = &[
    "send", "resend", "submit", "forward", "post", "tweet", "publish", "wyślij", "wyslij", "wysłać", "wyslac", "wyślę",
    "wysle", "prześlij", "przeslij", "przesłać", "przeslac", "opublikuj", "wrzuć", "wrzuc",
];
/// "press Return", "hit enter", "naciśnij enter": the key that sends.
const SEND_KEYS: &[&str] = &["return", "enter"];
const KEY_VERBS: &[&str] = &["press", "hit", "tap", "push", "naciśnij", "nacisnij", "wciśnij", "wcisnij"];
/// A send that would spend: buying and paying stay the owner's whatever their words.
const SPEND_WORDS: &[&str] = &[
    "buy", "pay", "purchase", "order", "checkout", "money", "payment", "donate", "subscribe", "kup", "kupić", "kupic",
    "zapłać", "zaplac", "zamów", "zamow", "przelew", "pieniądze", "pieniadze",
];

/// `quote` is the owner's: in one of their `recent` lines word for word, asking to send or post (a send verb, or
/// "press Return"), with no negation just before it and nothing that buys or pays. That is the whole check for
/// sending what was typed (Return after typing, or the app's Send or Post button): no label to name, no confirmation.
pub fn asks_to_send(quote: &str, recent: &[String]) -> Result<(), &'static str> {
    let Some((line, at, len)) = locate(quote, recent) else {
        return Err("owner_asked must quote {user}'s own recent words, as the transcript has them; these are not in their recent lines");
    };
    let q = &line[at..at + len];
    if q.iter().any(|w| SPEND_WORDS.contains(&w.as_str())) {
        return Err("buying and paying stay {user}'s: nothing that spends is sent for them");
    }
    let verb = (0..len).find(|&k| {
        SEND_VERBS.contains(&q[k].as_str()) || (k > 0 && SEND_KEYS.contains(&q[k].as_str()) && KEY_VERBS.contains(&q[k - 1].as_str()))
    });
    let Some(k) = verb else {
        return Err("owner_asked must be their words asking to send it (\"send it\", \"post that\", \"press Return\"), not other words of theirs");
    };
    let i = at + if SEND_KEYS.contains(&q[k].as_str()) { k - 1 } else { k };
    if negated(&line, i) {
        return Err("their words around it say not to send (or only if); ask them");
    }
    Ok(())
}
/// Whether `quote` has a word that buys or pays ("send the money"): such words never send anything (review 20 Nov).
pub fn mentions_spending(quote: &str) -> bool {
    words(quote).iter().any(|w| SPEND_WORDS.contains(&w.as_str()))
}
// ---- end send on his request ----

// ---- review 20 Nov (B1): the camera goes on only on the owner's words ----
/// The camera by name, English and Polish.
const CAMERA_WORDS: &[&str] = &["camera", "cam", "webcam", "kamera", "kamerę", "kamere", "kamerka", "kamerkę", "kamerke"];
/// Verbs that turn something on by themselves ("enable the camera", "włącz kamerę").
const ON_VERBS: &[&str] = &["enable", "activate", "start", "włącz", "wlacz", "uruchom", "odpal"];
/// Verbs that turn something on with "on" ("turn on the camera", "switch the camera on").
const TURN_VERBS: &[&str] = &["turn", "switch", "flip", "put"];

/// `quote` is the owner's: in one of their `recent` lines word for word, asking for the camera to go on ("camera on",
/// "turn on the camera", "switch the camera on", "enable the webcam", "włącz kamerę"), with no negation just before the
/// ask. Err says which part failed, for the agent.
pub fn asks_for_camera(quote: &str, recent: &[String]) -> Result<(), &'static str> {
    let Some((line, at, len)) = locate(quote, recent) else {
        return Err("owner_asked must quote {user}'s own recent words, as the transcript has them; these are not in their recent lines");
    };
    let end = at + len;
    let ask = (at..end).filter(|&c| CAMERA_WORDS.contains(&line[c].as_str())).find_map(|c| {
        // "camera on", "turn the camera on": "on" right after the camera.
        // A question about it ("is the camera on?") is not an ask.
        if line[c.saturating_sub(2)..c].iter().any(|w| ["is", "was", "czy", "jest"].contains(&w.as_str())) {
            return None;
        }
        if c + 1 < end && line[c + 1] == "on" {
            let start = (c.saturating_sub(3).max(at)..c).find(|&v| TURN_VERBS.contains(&line[v].as_str())).unwrap_or(c);
            return Some(start);
        }
        // "turn on the camera", "enable the camera", "włącz kamerę": the verb up to three words before.
        let from = c.saturating_sub(3).max(at);
        (from..c).find(|&v| {
            ON_VERBS.contains(&line[v].as_str()) || (line[v] == "on" && v > at && TURN_VERBS.contains(&line[v - 1].as_str()))
        })
        .map(|v| if line[v] == "on" { v - 1 } else { v })
    });
    let Some(i) = ask else {
        return Err("owner_asked must be their words asking for the camera to go on (\"camera on\", \"turn on the camera\"), not other words of theirs");
    };
    if negated(&line, i) {
        return Err("their words around it say not to (or only if); ask them");
    }
    Ok(())
}

// ---- hands (n1122/gestures; re-review R1) ----
/// Every whole line that asks for the hand bar's actions, as words: "[Heimdall,] [please] turn on [the] hand actions
/// [please]", and the same with "on" last. A closed set. The name is fixed: the agent can change the one it is called.
pub static HAND_ACTION_LINES: std::sync::LazyLock<Vec<Vec<&'static str>>> = std::sync::LazyLock::new(|| {
    let cores: [&[&str]; 4] = [
        &["turn", "on", "hand", "actions"],
        &["turn", "on", "the", "hand", "actions"],
        &["turn", "hand", "actions", "on"],
        &["turn", "the", "hand", "actions", "on"],
    ];
    let mut all = vec![];
    for core in cores {
        for name in [&[][..], &["heimdall"][..]] {
            for before in [&[][..], &["please"][..]] {
                for after in [&[][..], &["please"][..]] {
                    all.push([name, before, core, after].concat());
                }
            }
        }
    }
    all
});

/// Whether `line`, all of it, is one of [`HAND_ACTION_LINES`]. Only letters, spaces and a plain sentence's marks: a
/// question mark, quotation marks, a digit or a second paragraph make it another line.
pub fn hand_actions_line(line: &str) -> bool {
    let line = line.trim();
    if !line.chars().all(|c| c.is_ascii_alphabetic() || matches!(c, ' ' | ',' | '.' | '!')) {
        return false;
    }
    let said = words(line);
    HAND_ACTION_LINES.iter().any(|allowed| said == *allowed)
}

#[cfg(test)]
mod hand_action_asks {
    use super::{hand_actions_line as asks, HAND_ACTION_LINES};

    #[test]
    fn the_phrases_are_a_closed_set() {
        for said in [
            "turn on hand actions",
            "Turn on hand actions.",
            "Heimdall, turn on the hand actions",
            "Please turn hand actions on",
            "Heimdall, please turn the hand actions on, please!",
            "  turn on hand actions  ",
        ] {
            assert!(asks(said), "{said}");
        }
        assert_eq!(HAND_ACTION_LINES.len(), 32);
        for said in &*HAND_ACTION_LINES {
            assert!(asks(&said.join(" ")), "{said:?}");
        }
    }

    /// The re-review's table: the line, and the quote the old gate accepted for it.
    #[test]
    fn every_string_that_broke_the_old_gate_is_refused() {
        for (line, quote) in [
            ("put hand actions on hold", "put hand actions on"),
            ("leave hand actions on watch only", "hand actions on"),
            ("keep hand actions on watch only", "keep hand actions on"),
            ("turn on hand actions? no, not yet", "turn on hand actions"),
            ("should I turn on hand actions?", "turn on hand actions"),
            ("when do I turn on hand actions?", "turn on hand actions"),
            ("turn on hand actions after my test", "turn on hand actions"),
            ("once the test passes turn on hand actions", "turn on hand actions"),
            ("I will tell you when to turn on hand actions", "turn on hand actions"),
            ("the guide says after your test say turn on hand actions", "turn on hand actions"),
            ("turn off hand actions", "turn on hand actions"),
        ] {
            assert!(!asks(line), "{line}");
            if quote != "turn on hand actions" {
                assert!(!asks(quote), "the quote alone: {quote}");
            }
        }
        for line in [
            "",
            "hand actions on",
            "don't turn on hand actions",
            "dont turn on hand actions",
            "why are the hand actions on",
            "turn on hand actions?",
            "\u{201c}turn on hand actions\u{201d}",
            "\"turn on hand actions\"",
            "turn on hand actions: never",
            "turn on hand actions\nno, not yet",
            "OK turn on hand actions",
            "enable hand bar actions",
            "turn on the hand bar",
            "turn on hand actions please not",
            "someone, turn on hand actions",
        ] {
            assert!(!asks(line), "{line}");
        }
    }
}
// ---- end hands ----

/// Words that make a line a question about the camera, not an ask ("why", "is", "czy").
const QUESTION_WORDS: &[&str] = &["why", "what", "which", "how", "is", "are", "was", "were", "did", "does", "dlaczego", "czemu", "czy", "jak", "co"];
/// Verbs that pick a device ("use the iPhone camera", "switch to the Logitech", "użyj kamery z telefonu").
const PICK_VERBS: &[&str] = &["use", "switch", "pick", "choose", "select", "change", "uzyj", "użyj", "wybierz", "przełącz", "przelacz"];
/// Bug note 2026-11-20T13-35-29: `quote` is the owner's, in one of their `recent` lines word for word, and picks the
/// camera named `camera` (as the Camera menu lists it): a picking verb ("use", "switch to") at most four words before a
/// word of that camera's own name ("iPhone" in "Toby's iPhone Camera"; "phone" counts for "iPhone"), not inside a
/// question ("why is it using my phone camera", "why did you switch to the iPhone"), with no negation just before it.
/// Err says which part failed, for the agent.
pub fn asks_for_camera_device(quote: &str, recent: &[String], camera: &str) -> Result<(), &'static str> {
    let Some((line, at, len)) = locate(quote, recent) else {
        return Err("owner_asked must quote {user}'s own recent words, as the transcript has them; these are not in their recent lines");
    };
    let quoted = &line[at..at + len];
    // The camera's own words: not "camera", not the owner's name before an apostrophe-s, at least three letters.
    let own: Vec<String> = camera
        .split_whitespace()
        .filter(|t| !t.contains(['\'', '’']))
        .flat_map(words)
        .filter(|w| w.chars().count() >= 3 && !CAMERA_WORDS.contains(&w.as_str()))
        .collect();
    let names = |w: &str| own.iter().any(|o| o == w || (w.chars().count() >= 4 && o.contains(w)));
    let Some(i) = quoted.iter().position(|w| names(w)) else {
        return Err("owner_asked must name that camera in their own words (\"use the iPhone camera\")");
    };
    let name_at = at + i;
    let Some(verb) = (name_at.saturating_sub(4).max(at)..name_at).rev().find(|&v| PICK_VERBS.contains(&line[v].as_str())) else {
        return Err("owner_asked must be their words picking that camera (\"use the iPhone camera\"), not other words of theirs");
    };
    if line[..verb].iter().any(|w| QUESTION_WORDS.contains(&w.as_str())) {
        return Err("a question about the camera is not an ask to pick it; ask them");
    }
    if negated(&line, verb) || negated(&line, name_at) {
        return Err("their words around it say not to (or only if); ask them");
    }
    Ok(())
}
// ---- end review 20 Nov (B1) ----

/// The words that ask to forget recorded content (`forget_range`), English and Polish.
const FORGET_VERBS: &[&str] = &[
    "delete", "forget", "remove", "erase", "wipe", "purge", "destroy", "scrub", "usuń", "usun", "skasuj", "wymaż", "wymaz",
    "zapomnij", "wyczyść", "wyczysc",
];
/// What a forget ask names after its verb: footage, a recording, the screen, screenshots or a stretch of time.
const FORGET_OBJECTS: &[&str] = &[
    "footage", "recording", "recordings", "recorded", "video", "videos", "screen", "screens", "seeing", "screenshot",
    "screenshots", "capture", "captures", "minute", "minutes", "hour", "hours", "seconds", "nagranie", "nagrania", "nagrań",
    "ekran", "ekranu", "wideo", "minut", "minuty", "minutę", "godzinę", "godziny", "zrzuty", "zrzut",
];

/// The wider scope needs an unqualified range or explicit all-recording
/// request. Check the surrounding line too, so trimming the quoted words
/// cannot turn "delete the last minute of screen only" into consent.
pub fn asks_to_forget_all(quote:&str,recent:&[String])->Result<(),&'static str> {
    asks_to_forget(quote,recent)?;
    let (line,at,len)=locate(quote,recent).ok_or("missing request")?;
    let has=|words:&[String],set:&[&str]|words.iter().any(|w|set.contains(&w.as_str()));
    let quoted=&line[at..at+len];
    let broad=has(quoted,&["everything","all","every","wszystko","wszystkie"]);
    // A list of forbidden nouns misses new sources ("gaze", an app name, etc.).
    // Only expand a plain time request or a request for all recordings. Any
    // unrecognised qualifier anywhere in the original line needs clarification.
    let plain = line.iter().all(|word| FORGET_VERBS.contains(&word.as_str())
        || word.bytes().all(|c| c.is_ascii_digit())
        || matches!(word.as_str(),
            "heimdall" | "please" | "can" | "could" | "you" | "the" | "my" | "last" | "past" | "previous" |
            "a" | "an" | "one" | "two" | "three" | "four" | "five" | "six" | "seven" | "eight" | "nine" |
            "ten" | "eleven" | "twelve" | "fifteen" | "twenty" | "thirty" | "forty" | "fifty" | "half" |
            "minute" | "minutes" | "hour" | "hours" | "seconds" | "from" | "of" | "to" | "between" | "and" |
            "all" | "everything" | "every" | "recording" | "recordings" | "recorded" |
            "proszę" | "wszystko" | "wszystkie" | "nagrania" | "nagranie" | "z" | "ostatnich" | "ostatnią" |
            "dwie" | "trzy" | "pięć" | "dziesięć" | "minut" | "minuty" | "minutę" | "godzinę" | "godziny"));
    let interval=has(quoted,&["minute","minutes","hour","hours","seconds","minut","minuty","minutę","godzinę","godziny"]);
    if !plain || !(broad || interval) {
        return Err("the request must cover the entire recording interval, including sound and transcripts")
    }
    Ok(())
}

/// `quote` is the owner's: in one of their `recent` lines word for word, asking to delete or forget recorded footage
/// ("delete the last five minutes of seeing footage", "usuń nagranie ekranu z ostatnich dziesięciu minut"): a verb
/// that removes, then what it removes, with no negation just before the verb. Err says which part failed.
pub fn asks_to_forget(quote: &str, recent: &[String]) -> Result<(), &'static str> {
    let Some((line, at, len)) = locate(quote, recent) else {
        return Err("owner_asked must quote {user}'s own recent words, as the transcript has them; these are not in their recent lines");
    };
    let Some(i) = (at..at + len).find(|&i| FORGET_VERBS.contains(&line[i].as_str())) else {
        return Err("owner_asked must be their words asking to delete or forget recorded footage, not other words of theirs");
    };
    if !(i + 1..at + len).any(|j| FORGET_OBJECTS.contains(&line[j].as_str())) {
        return Err("owner_asked must say what they want forgotten: the footage, the recording, the screen or a stretch of time");
    }
    if negated(&line, i) {
        return Err("their words around it say not to (or only if); ask them");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn said(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_label_counts_only_when_his_words_name_it_whole() {
        let recent = said(&["Yes, press Send on that draft", "don't delete anything", "delete message from foster please"]);
        assert!(names_label("press Send", &recent, "Send"));
        assert!(!names_label("press Send", &recent, "Send Message"), "the whole label");
        assert!(!names_label("delete anything", &recent, "Delete"), "negated");
        assert!(names_label("delete message from foster", &recent, "Delete Message"));
        assert!(!names_label("send it now", &recent, "Send"), "not his words");
        assert!(!names_label("press Send", &recent, ""), "an unnamed element is never named");
    }

    /// Toby, 19 Nov 13:13: his words asking to send are the whole check; no label, no confirmation. Buying and paying
    /// stay his.
    #[test]
    fn asks_to_send_takes_his_words_asking_to_send() {
        let recent = said(&[
            "write hey I'll be late and send it to Anna",
            "type that in Discord and press enter",
            "wyślij to Ani",
            "don't send it yet",
            "write see you then in the reply",
            "send the money to Anna",
            "post that on the channel",
        ]);
        assert!(asks_to_send("send it to Anna", &recent).is_ok());
        assert!(asks_to_send("and send it", &recent).is_ok());
        assert!(asks_to_send("press enter", &recent).is_ok());
        assert!(asks_to_send("wyślij to Ani", &recent).is_ok());
        assert!(asks_to_send("post that", &recent).is_ok());
        assert!(asks_to_send("send it yet", &recent).is_err(), "negated just before");
        assert!(asks_to_send("write see you then in the reply", &recent).is_err(), "no ask to send");
        assert!(asks_to_send("send the money", &recent).unwrap_err().contains("buying and paying"));
        assert!(asks_to_send("send it now", &recent).is_err(), "not his words");
        assert!(asks_to_send("enter", &recent).is_err(), "a key with no press");
    }

    /// Review 20 Nov (B1): the camera goes on only on his words asking for it.
    #[test]
    fn asks_for_camera_takes_only_his_words_asking_for_it() {
        let recent = said(&[
            "don't turn the camera on",
            "is the camera on?",
            "camera on",
            "OK turn on the camera please",
            "switch the camera on for a bit",
            "włącz kamerę",
            "what was I looking at a minute ago",
            "camera off",
        ]);
        assert!(asks_for_camera("camera on", &recent).is_ok());
        assert!(asks_for_camera("turn on the camera", &recent).is_ok());
        assert!(asks_for_camera("switch the camera on", &recent).is_ok());
        assert!(asks_for_camera("włącz kamerę", &recent).is_ok());
        assert!(asks_for_camera("turn the camera on", &recent).is_err(), "negated just before");
        assert!(asks_for_camera("is the camera on", &recent).is_err(), "a question is not an ask, even before his ask");
        assert!(asks_for_camera("is the camera on", &recent).is_err(), "a question is not an ask");
        assert!(asks_for_camera("what was I looking at a minute ago", &recent).is_err(), "no ask for the camera");
        assert!(asks_for_camera("camera off", &recent).is_err());
        assert!(asks_for_camera("enable the webcam", &recent).is_err(), "not his words");
    }

    /// Bug note 2026-11-20T13-35-29: a camera other than the built-in one only on his words picking it.
    #[test]
    fn asks_for_camera_device_takes_only_his_words_naming_that_camera() {
        let recent = said(&[
            "use the iPhone camera for now",
            "don't use my phone camera",
            "what camera is on?",
            "switch to the Logitech",
            "why is it using my phone camera",
            "is the iPhone camera on",
            "why did you switch to the iPhone camera",
        ]);
        let phone = "Toby’s iPhone Camera";
        assert!(asks_for_camera_device("use the iPhone camera", &recent, phone).is_ok());
        assert!(asks_for_camera_device("switch to the Logitech", &recent, "Logitech BRIO").is_ok());
        assert!(asks_for_camera_device("use my phone camera", &recent, phone).is_err(), "negated just before");
        assert!(asks_for_camera_device("what camera is on", &recent, phone).is_err(), "does not name it");
        assert!(asks_for_camera_device("use the iPhone camera", &recent, "Logitech BRIO").is_err(), "names another camera");
        assert!(asks_for_camera_device("use the Sony camera", &recent, "Sony ZV-1").is_err(), "not his words");
        assert!(asks_for_camera_device("why is it using my phone camera", &recent, phone).is_err(), "a complaint is not an ask");
        assert!(asks_for_camera_device("is the iPhone camera on", &recent, phone).is_err(), "a question is not an ask");
        assert!(asks_for_camera_device("why did you switch to the iPhone camera", &recent, phone).is_err(), "a question with the verb is not an ask");
    }

    #[test]
    fn asks_to_forget_needs_a_removing_verb_and_what_it_removes() {
        let recent = said(&[
            "Heimdall, I need you to delete the last five minutes of seeing footage without looking at it... maybe the last ten minutes.",
            "don't delete the recording",
            "delete that file",
            "usuń nagranie ekranu z ostatnich dziesięciu minut",
            "what if you delete the last hour of video",
        ]);
        assert!(asks_to_forget("delete the last five minutes of seeing footage", &recent).is_ok());
        assert!(asks_to_forget("I need you to delete the last five minutes", &recent).is_ok());
        assert!(asks_to_forget("usuń nagranie ekranu", &recent).is_ok());
        assert!(asks_to_forget("delete the recording", &recent).is_err(), "negated just before");
        assert!(asks_to_forget("delete that file", &recent).is_err(), "not footage or a stretch of time");
        assert!(asks_to_forget("delete the last hour of video", &recent).is_err(), "an if before the ask");
        assert!(asks_to_forget("delete the last hour of footage", &recent).is_err(), "not their words");
        assert!(asks_to_forget("the last five minutes of seeing footage", &recent).is_err(), "no verb in the quote");
    }

    // Review 19 Nov (S2): the matcher is back for a Control Apps the owner switched off themself.
    #[test]
    fn asks_that_turn_control_on() {
        for (line, quote) in [
            ("Okay, turn on computer control please", "turn on computer control"),
            ("You can control my apps now", "You can control my apps"),
            ("go ahead and click it for me", "go ahead and click it for me"),
            ("Heimdall, turn on control apps so you can mute people", "turn on control apps"),
            ("Enable accessibility control for this", "Enable accessibility control"),
            ("turn the computer control on", "turn the computer control on"),
            ("Just take control of my Mac and do it", "take control of my Mac"),
            ("click Mute for me", "click Mute for me"),
        ] {
            assert_eq!(asks_for_control(quote, &said(&[line])), Ok(()), "{line}");
        }
    }

    #[test]
    fn words_that_only_mention_it_are_refused() {
        for line in [
            "my computer is slow",
            "My computer is slow, click on that link",
            "where is the remote control",
            "the controller is broken",
            "turn on the remote control",
            "I control my own schedule",
            "mute foster in Discord",
        ] {
            assert!(asks_for_control(line, &said(&[line])).is_err(), "{line}");
        }
    }

    #[test]
    fn a_negation_or_an_if_voids_the_ask() {
        for (line, quote) in [
            ("Don't turn on computer control", "turn on computer control"),
            ("never enable computer control", "enable computer control"),
            ("what happens if you turn on computer control", "turn on computer control"),
        ] {
            assert!(asks_for_control(quote, &said(&[line])).is_err(), "{line}");
        }
    }

    #[test]
    fn the_quote_must_be_his_words() {
        // The agent's paraphrase, or an ask he never made.
        assert!(asks_for_control("turn on computer control", &said(&["Can you mute foster?"])).is_err());
        assert!(asks_for_control("turn on computer control", &[]).is_err());
    }
}
