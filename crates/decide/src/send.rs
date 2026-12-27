//! Text-only dispatch over one rolling conversation. No silence timer or score threshold.
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use crate::names::Names;

pub const WINDOW: usize = 2000;
/// Decider V9 mmBERT's window: its training rows' ceiling, 3,584 tokens with `<bos>` and `<eos>` (datasets/v9-mmbert),
/// counted by its engine's tokenizer as it reads them; no question text (its heads replace the questions).
pub const WINDOW_V9: usize = 3584;
/// The most tokens any decider's request may read (the answers' checks): V9's window and a screen-command marker.
pub const MAX_WINDOW: usize = 3648;

/// How a request is fitted for the loaded decider: the d1-2B deciders count the question text plus the template's
/// envelope inside 2,000 tokens; V9 mmBERT reads the state alone inside 3,584 (`reserve`: a marker line it puts first).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub tokens: usize,
    pub question_overhead: bool,
    pub reserve: usize,
}
impl Window {
    pub const D1: Window = Window { tokens: WINDOW, question_overhead: true, reserve: 0 };
    pub const ENCODER: Window = Window { tokens: WINDOW_V9, question_overhead: false, reserve: 0 };
    /// V9's screen-command check: the marker line (`Screen question: take a screenshot`) comes before the state.
    pub const ENCODER_COMMAND: Window = Window { tokens: WINDOW_V9, question_overhead: false, reserve: 16 };
    /// The state's budget for this question.
    pub fn budget(self, question: &Value, tokens: &mut impl FnMut(&str) -> Result<usize>) -> Result<usize> {
        let overhead = if self.question_overhead { tokens(&question.to_string())? + 128 } else { self.reserve };
        ensure!(overhead < self.tokens, "send question exceeds window");
        Ok(self.tokens - overhead)
    }
}
/// How long after Heimdall's voice its finish time is restored across a restart (`bridge::Tools`). There is no
/// follow-up window any more (decision 33, 28 Oct 20:43): every sentence goes to the decider with its context.
pub const FOLLOW_UP_NS: u64 = 30_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    Send,
    Wait,
    NotForHeimdall,
}
impl Choice {
    pub fn key(self) -> &'static str {
        match self {
            Self::Send => "send",
            Self::Wait => "wait",
            Self::NotForHeimdall => "not_for_heimdall",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    D1,
    Name,
    SendIt,
    /// Archived records only: the 30-second follow-up window after Heimdall's voice, removed 29 Oct (decision 33:
    /// "Okay, give me a sec" woke Heimdall inside it). Never produced now.
    FollowUp,
    Typed,
    /// Toby spoke just after Heimdall's question card appeared and d1 gave send a lower score than its top choice but
    /// above the card's bar (the host decides it, app/src/bridge/questions.rs; 19 Oct 18:45:00 "Yes, but let's keep it
    /// as a separate project" scored send 0.41, not_for_heimdall 0.51).
    OpenQuestion,
    /// Toby dropped something onto the notch while saying this, or just before he started (app/src/pipeline/drops.rs).
    Dropped,
    /// A call guest Toby listens to addressed Heimdall by name (`addressed_by_name`). The host decides it from the
    /// speaker's listen switch (app/src/pipeline/listen_to.rs), never d1: d1 learned only Toby's wakes.
    Guest,
    /// Toby's first line on a live phone stream he started with a press (13 Nov: streaming is the phone's only way to
    /// talk): addressed to Heimdall as a push-to-talk press is, whatever d1 would say (app/src/phone_mic.rs).
    PhonePress,
    /// Toby's line within his turn still open after a decider send (night1206 silentsend, bug note
    /// 2026-12-06T21-17-24; app/src/bridge/hold.rs `open_turn`): his further words steer the run that send started,
    /// whatever d1 says about them alone. The host decides it, never d1.
    OpenTurn,
}
pub fn explicit_trigger(
    text: &str,
    toby: bool,
    at_ns: u64,
    finished_ns: Option<u64>,
) -> Option<Trigger> {
    explicit_trigger_for(&crate::names::current(), text, toby, at_ns, finished_ns)
}
/// 17 Dec ASR misses. Only a verified owner final can use these ambiguous
/// standalone forms. Never extend the guest, partial or call address vocabulary.
pub fn isolated_owner_wake(n: &Names, text: &str, verified_owner: bool) -> Option<Trigger> {
    if !verified_owner || n.assistant != crate::names::DEFAULT_ASSISTANT {
        return None;
    }
    let words = text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty())
        .map(str::to_lowercase).collect::<Vec<_>>();
    matches!(words.join(" ").as_str(), "haimdol" | "hi my toll" | "time doll").then_some(Trigger::Name)
}

/// Keep the final-only, verified vocabulary out of partial and guest detection.
pub fn final_trigger_for(n: &Names, text: &str, eligible: bool, verified_owner: bool, at_ns: u64, finished_ns: Option<u64>) -> Option<Trigger> {
    explicit_trigger_for(n, text, eligible, at_ns, finished_ns)
        .or_else(|| isolated_owner_wake(n, text, eligible && verified_owner))
}

/// `explicit_trigger` for these names: the assistant's configured name wakes it (`crate::names`).
pub fn explicit_trigger_for(
    n: &Names,
    text: &str,
    toby: bool,
    at_ns: u64,
    finished_ns: Option<u64>,
) -> Option<Trigger> {
    if !toby {
        return None;
    }
    let words: Vec<_> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect();
    if spelled_vocative_for(n, text) || words.iter().any(|w| exact_name_for(n, w)) || n.mentioned(&words) || trailing_spelling_for(n, text)
        || heimdall_spelled_address(n, text) {
        Some(Trigger::Name)
    } else if send_it_command_for(n, text) {
        Some(Trigger::SendIt)
    } else {
        // No follow-up window (decision 33): a reply right after Heimdall spoke is the decider's, like any sentence.
        let _ = (at_ns, finished_ns);
        None
    }
}
/// Heimdall's observed spellings while the assistant is called Heimdall (the default: exactly as before names), and
/// for any other name the name opening a sentence, with an edit budget that shrinks with the name's length.
fn spelled_vocative_for(n: &Names, text: &str) -> bool {
    let heimdall = n.assistant == crate::names::DEFAULT_ASSISTANT && heimdall_vocative(text);
    heimdall || (n.wake != Names::default().wake && sentence_starts(&text.trim_start().to_lowercase()).any(|s| opens_with_wake(n, s)))
}
fn heimdall_vocative(text: &str) -> bool {
    let lower = text.trim_start().to_lowercase().replace('’', "'");
    let dull_vocative = lower
        .strip_prefix("i'm dull")
        .is_some_and(|s| s.trim_start().starts_with(','));
    dull_vocative || sentence_starts(&lower).any(|s| (opens_with_name_spelling(s) && !states_about_name(s)) || whole_sentence_spelling(s))
}
/// An observed spelling set off by a comma that ends the line is an address too ("I am back for sure now, Hamdow.", bug
/// note 2026-11-12T17-36-58); one with more words after it is not ("Examples, e.g. Hamdel, are data").
fn trailing_spelling_for(n: &Names, text: &str) -> bool {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    n.assistant == crate::names::DEFAULT_ASSISTANT
        && tokens.len() >= 2
        && tokens[tokens.len() - 2].ends_with(',')
        && KNOWN_ONE_WORD.contains(&bare(tokens[tokens.len() - 1]).as_str())
}
// ---- name spotting, night 1115 (lane call): trailing vocatives and ambiguous mishearings ----
/// Words that close a greeting or a check just before a vocative: "hello", "hear me", "you there" (decider misses
/// of 12–14 Nov: "Do you hear me, Idol?", "Hey, you there Heimdall?").
fn vocative_lead(words: &[String]) -> bool {
    let n = words.len();
    let last = |k: usize, w: &[&str]| n >= k && words[n - k..].iter().zip(w).all(|(a, b)| a == b);
    last(1, &["hello"]) || last(1, &["hi"]) || last(1, &["hey"]) || last(2, &["hear", "me"]) || last(2, &["you", "there"])
}
/// Heimdall (the default name) addressed by a known mishearing outside a sentence start: a trailing vocative after a
/// comma or after "hello / hear me / you there" ("Can you hear me Hamdal?"; an ordinary-word mishearing only after
/// those), or one of the `AMBIGUOUS_ONE_WORD`
/// mishearings, which are ordinary words and count only set off as an address (`ambiguous_address`).
fn heimdall_spelled_address(n: &Names, text: &str) -> bool {
    if n.assistant != crate::names::DEFAULT_ASSISTANT {
        return false;
    }
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let norm: Vec<String> = tokens.iter().map(|t| bare(t)).filter(|w| !w.is_empty()).collect();
    // An ordinary word after a comma can be an apposition ("The idol of the village, Handel."): those need the lead.
    let lead = norm.len() >= 2 && vocative_lead(&norm[..norm.len() - 1]);
    let comma = tokens.len() >= 2 && tokens[tokens.len() - 2].ends_with(',');
    let trailing = norm.last().is_some_and(|w| (KNOWN_ONE_WORD.contains(&w.as_str()) && (comma || lead))
        || (AMBIGUOUS_ONE_WORD.contains(&w.as_str()) && lead));
    let lower = text.trim_start().to_lowercase();
    trailing || sentence_starts(&lower).any(ambiguous_address)
}
/// Mishearings of the name that are also ordinary words ("Idol", "Handel", "Hamilton"): an address only when one opens
/// the sentence (after at most a greeting) and is set off by punctuation or ends it ("Handel, open it.", "Idol?"), or is
/// followed by a request ("Hamilton check the license", "Handel can you…"); never mid-sentence or as a subject
/// ("Hamilton is a great musical", "I love Handel").
fn ambiguous_address(sentence: &str) -> bool {
    let tokens: Vec<&str> = sentence.split_whitespace().take(6).collect();
    let skip = tokens.iter().take(2).take_while(|t| matches!(bare(t).as_str(), "hey" | "hello" | "hi" | "yo" | "ok" | "okay")).count();
    let Some(first) = tokens.get(skip) else { return false };
    if !AMBIGUOUS_ONE_WORD.contains(&bare(first).as_str()) {
        return false;
    }
    if skip + 1 == tokens.len() || first.trim_end_matches(['"', '\'', '’', '”', ')']).ends_with([',', ';', ':', '.', '!', '?']) {
        return true;
    }
    let next = bare(tokens[skip + 1]);
    let request = |w: &str| imperative_verb(w) || matches!(w, "can" | "could" | "would" | "will" | "please" | "do" | "are");
    // "Hamilton checked the license" (12 Nov 17:13) was "Heimdall, check the license": a verb's past form after it.
    // Only with an object after it ("…checked the license"): "Hamilton finished fifth" or "started from pole" is racing
    // talk, not an address (night 1115 review N1).
    let past = next.strip_suffix("ed").is_some_and(|v| imperative_verb(v)) || next.strip_suffix('d').is_some_and(|v| imperative_verb(v));
    let object = tokens.get(skip + 2).is_some_and(|t| matches!(bare(t).as_str(), "the" | "my" | "this" | "that" | "it" | "our" | "your"));
    request(&next) || (past && object)
}
// ---- end name spotting, night 1115 ----
/// The sentence starting `s` is one of `KNOWN_WHOLE_SENTENCE` and nothing else ("Hi Dal." or "Hi Dal?").
fn whole_sentence_spelling(s: &str) -> bool {
    let sentence = s.split(['.', '!', '?']).next().unwrap_or("");
    let words: Vec<&str> = sentence.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    KNOWN_WHOLE_SENTENCE.contains(&words.join(" ").as_str())
}
/// A sentence that opens with the exact name as the subject of a statement ("Heimdall is searching already."):
/// `name_is_subject` on its first name word.
fn states_about_name(sentence: &str) -> bool {
    let tokens: Vec<&str> = sentence.split_whitespace().take(6).collect();
    let norm: Vec<String> = tokens.iter().map(|t| bare(t)).collect();
    norm.iter().take(3).position(|w| exact_heimdall(w)).is_some_and(|i| name_is_subject(&tokens, &norm, i))
}
fn exact_name_for(n: &Names, w: &str) -> bool {
    (n.assistant == crate::names::DEFAULT_ASSISTANT && exact_heimdall(w)) || n.exact(w)
}
fn exact_heimdall(w: &str) -> bool {
    // VM runs 5 Nov: Parakeet hears Phonon S's "Heimdall" as "Hindor" or "Hindol".
    matches!(w, "heimdall" | "heimdal" | "heimdell" | "hemdall" | "hemdal" | "haimdall" | "haimdal" | "hindor" | "hindol")
}
/// A token's letters and digits, lowercased, apostrophes dropped ("Don't," → "dont").
fn bare(token: &str) -> String {
    token.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}
fn ends_clause(token: &str) -> bool {
    token.trim_end_matches(['"', '\'', '’', '”', ')']).ends_with(['.', '!', '?', ',', ';', ':'])
}

// ---- Night review 20→21 Oct (listen part): "send it" in sentences, and triggers during calls.

/// Night review D4: "send it" is a command only when it opens its clause, after at most interjections or the name
/// ("Okay, send it now.", "send it with the current branch"), or follows a request frame that opens its clause ("can
/// you send it", "let's send it", "you can send it now"; review 21 Oct), or joins another command ("write the reply
/// and send it"); and it is not the subject of a statement ("…not yet, send it is not finished") or of "or not". Talk
/// about sending is not: "…decide whether to send it or not" (16 Oct), "we want to send it to the LLM" (17 Oct), "the
/// last hundred characters send it to the decision model" (19 Oct 16:51), "…whether to send it or not?" (20 Oct
/// 19:14), "so you can send it to the decider" (a purpose clause).
#[cfg(test)]
fn send_it_command(text: &str) -> bool {
    send_it_command_for(&Names::default(), text)
}
fn send_it_command_for(n: &Names, text: &str) -> bool {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let norm: Vec<String> = tokens.iter().map(|t| bare(t)).collect();
    (0..tokens.len().saturating_sub(1)).any(|i| {
        if norm[i] != "send" || norm[i + 1] != "it" || ends_clause(tokens[i]) {
            return false;
        }
        let (j, at_start) = leads_back(n, &tokens, &norm, i);
        let joined = (j..i).any(|a| matches!(norm[a].as_str(), "and" | "then") && conjunct_command(n, &tokens, &norm, a));
        let opens = at_start || joined || framed(n, &tokens, &norm, j);
        // Not a statement about "it": "send it is not finished", "send it or not".
        let next = |k: usize| if ends_clause(tokens[i + 1]) { "" } else { norm.get(i + 1 + k).map_or("", String::as_str) };
        let statement = matches!(next(1), "is" | "was" | "isnt" | "wasnt") || (next(1) == "or" && next(2) == "not");
        opens && !statement
    })
}
fn send_lead(n: &Names, w: &str) -> bool {
    const LEADS: &[&str] = &["yo", "hey", "hi", "hello", "oh", "ok", "okay", "yeah", "yes", "yep", "so", "and", "then", "now", "just", "please", "um", "uh", "well", "alright", "right", "go", "ahead"];
    LEADS.contains(&w) || exact_name_for(n, w)
}
/// Walks back from `i` over lead words: the first lead position, and whether a clause starts there.
fn leads_back(n: &Names, tokens: &[&str], norm: &[String], mut i: usize) -> (usize, bool) {
    loop {
        if i == 0 || ends_clause(tokens[i - 1]) {
            return (i, true);
        }
        if !send_lead(n, &norm[i - 1]) {
            return (i, false);
        }
        i -= 1;
    }
}
/// The same request frames as the screen crate's quick commands, plus "you can/could/may" and "let us".
const SEND_FRAMES: &[&[&str]] = &[
    &["can", "you"],
    &["could", "you"],
    &["would", "you"],
    &["will", "you"],
    &["want", "you", "to"],
    &["need", "you", "to"],
    &["like", "you", "to"],
    &["lets"],
    &["let", "us"],
    &["you", "can"],
    &["you", "could"],
    &["you", "may"],
];
/// A request frame ends at `end` and itself opens its clause, optionally after "I"/"I'd" ("I want you to send it").
/// "so you can" is a purpose clause and "…, and you can" an explanation, not requests.
fn framed(n: &Names, tokens: &[&str], norm: &[String], end: usize) -> bool {
    SEND_FRAMES.iter().any(|f| {
        if end < f.len() || !norm[end - f.len()..end].iter().zip(f.iter()).all(|(a, b)| a == b) {
            return false;
        }
        let mut k = end - f.len();
        if tokens[k..end - 1].iter().any(|t| ends_clause(t)) {
            return false;
        }
        if k > 0 && matches!(norm[k - 1].as_str(), "i" | "id") && !ends_clause(tokens[k - 1]) {
            k -= 1;
        }
        let (start, at_start) = leads_back(n, tokens, norm, k);
        at_start && !(f[0] == "you" && norm[start..k].iter().any(|w| w == "so" || w == "and" || w == "then"))
    })
}
/// Whether the clause joined by "and"/"then" at `join` is itself a command: its first word after lead words (and an
/// optional request frame) is an imperative verb, within ten words of the clause start. Same rule and verb list as
/// the screen crate's quick commands.
fn conjunct_command(n: &Names, tokens: &[&str], norm: &[String], join: usize) -> bool {
    let mut s = join;
    while s > 0 && !ends_clause(tokens[s - 1]) && !matches!(norm[s - 1].as_str(), "but" | "so") {
        s -= 1;
        if join - s > 10 {
            return false;
        }
    }
    let skip_leads = |mut k: usize| {
        while k < join && send_lead(n, &norm[k]) {
            k += 1;
        }
        k
    };
    let mut k = skip_leads(s);
    if k >= join {
        return true;
    }
    let subject = usize::from(matches!(norm[k].as_str(), "i" | "id"));
    if let Some(f) = SEND_FRAMES.iter().filter(|f| f[0] != "you").find(|f| {
        let at = k + subject;
        at + f.len() <= join && norm[at..at + f.len()].iter().zip(f.iter()).all(|(a, b)| a == b)
    }) {
        k = skip_leads(k + subject + f.len());
    }
    k < join && imperative_verb(&norm[k])
}
fn imperative_verb(w: &str) -> bool {
    matches!(
        w,
        "open" | "close" | "go" | "come" | "scroll" | "click" | "tap" | "press" | "switch" | "pull" | "bring" | "find"
            | "check" | "move" | "zoom" | "select" | "navigate" | "show" | "run" | "launch" | "start" | "play" | "type"
            | "read" | "search" | "load" | "refresh" | "reload" | "focus" | "put" | "grab"
            | "try" | "pick" | "turn" | "hover" | "expand" | "collapse" | "copy" | "paste" | "drag" | "write" | "draw"
            | "list" | "give" | "wait" | "fix" | "change" | "edit" | "add" | "remove" | "rename" | "save"
            | "send" | "tell" | "record" | "stop" | "pause" | "resume" | "restart" | "build" | "install" | "update"
            | "compare" | "highlight" | "circle" | "point" | "mark" | "fill" | "enter" | "upload" | "download"
            | "attach" | "share" | "jump" | "head" | "minimize" | "maximize" | "resize" | "set" | "hide"
            | "look" | "see" | "watch" | "listen" | "pay" | "hold" | "drop" | "split" | "sort" | "filter" | "test"
            | "finish" | "draft" | "reply" | "answer" | "commit" | "push" | "merge"
    )
}
/// d1's `not_for_heimdall` probability at or above which a line said during a call is part of the call: 0.5 is a
/// majority of d1's probability mass. Night review D3, 20 Oct Discord call: the follow-up window woke the agent on
/// "It's more." (0.59) and "Oh yeah … talking with Kanan…" (0.70), "send it" on "Yo, send it, send me, send me." to
/// Foster (0.70), the name on "…remember Heimdall? Like the thing I was doing?" (0.76) — all NO_REPLY. Outside calls
/// the same overrides are often right ("that live dashboard page looks absolutely disgusting", follow-up at 0.68,
/// answered), so the rule holds only during a call.
pub const CALL_NOT_FOR: f32 = 0.5;
/// A call is going on while another participant's line ended this recently (20 Oct: every in-call trigger came
/// 0–36 s after a call line; the nearest out-of-call trigger 157 s after one).
pub const CALL_ACTIVE_NS: u64 = 120_000_000_000;
/// A call line ending this soon after a goodbye is the call's own goodbye ("See ya." after his "See ya, sir"), not the
/// call going on.
pub const FAREWELL_SLACK_NS: u64 = 5_000_000_000;
/// A goodbye ends the call (29 Oct 22:27: Toby said "See ya, sir", Skyline "See ya.", he left Discord; for the next two
/// minutes his lines to Heimdall, sent by V5 at 0.93, 0.82 and 0.72, were held as call chatter). A farewell, English or
/// Polish, ends the line, followed by at most one word ("See ya, sir", "Bye, man"): "na razie nie wiem" ("so far") and
/// "I gotta go check the logs" are not goodbyes (review 29 Oct). An unambiguous goodbye ending any sentence of the line
/// counts too (bug 2026-11-04T17-48-24: Angel's "Sorry, bro, take care. Good luck." and Toby's "Okay man, I gotta go. I
/// will probably come back later. …" closed nothing, and Heimdall held his replies for two more minutes); "see you" and
/// "na razie" only end the line ("Nice to see you. So, about the build", "Nie wiem na razie. Ale…").
pub fn farewell(text: &str) -> bool {
    const ANY_SENTENCE: &[&[&str]] = &[&["see", "you", "later"], &["see", "you", "tomorrow"], &["cya"], &["bye"], &["goodbye"], &["goodnight"],
        &["gotta", "go"], &["got", "to", "go"], &["talk", "to", "you", "later"], &["catch", "you", "later"], &["peace", "out"], &["take", "care"],
        &["do", "zobaczenia"], &["dobranoc"]];
    const LINE_END: &[&[&str]] = &[&["see", "ya"], &["see", "you"], &["na", "razie"], &["narazie"], &["nara"]];
    let ends = |words: &[String], phrase: &[&str]| (0..=1).any(|tail| words.len() >= phrase.len() + tail
        && words[words.len() - tail - phrase.len()..words.len() - tail].iter().zip(phrase).all(|(a, b)| a == b));
    let line = call_words(text);
    LINE_END.iter().chain(ANY_SENTENCE).any(|p| ends(&line, p))
        || text.split(['.', '!', '?', '\n']).any(|sentence| { let words = call_words(sentence); ANY_SENTENCE.iter().any(|p| ends(&words, p)) })
}
fn call_words(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '’')).filter(|w| !w.is_empty()).map(|w| w.to_lowercase().replace('’', "'")).collect()
}
/// Toby tells Heimdall he is out of the call, or that it may talk to him again (bug 2026-11-04T17-48-24, 17:46-17:47:
/// "you can talk to me now", "you can talk to me right now. I am off the call."): his line ends the call like a
/// goodbye. A phrase anywhere in the line, unless "not" (or a "n't") comes just before it ("I'm not off the call yet")
/// or it is a condition ("tell me when I'm off the call", "wait till I'm off the call"). Talk with "me" only: "I can
/// talk now" after unmuting is said to the call.
pub fn off_call(text: &str) -> bool {
    const PHRASES: &[&[&str]] = &[&["off", "the", "call"], &["left", "the", "call"], &["out", "of", "the", "call"], &["off", "discord"],
        &["talk", "to", "me", "now"], &["talk", "to", "me", "right", "now"], &["speak", "to", "me", "now"],
        &["możesz", "do", "mnie", "mówić"], &["mozesz", "do", "mnie", "mowic"], &["skończyłem", "rozmowę"], &["skonczylem", "rozmowe"]];
    let words = call_words(text);
    let negated = |i: usize| words[i.saturating_sub(2)..i].iter().any(|w| matches!(w.as_str(), "not" | "never" | "nie" | "dont" | "cant") || w.ends_with("n't"));
    let conditional = |i: usize| words[i.saturating_sub(3)..i].iter()
        .any(|w| matches!(w.as_str(), "when" | "until" | "till" | "til" | "after" | "once" | "before" | "if" | "gdy" | "kiedy" | "jak" | "zanim"));
    PHRASES.iter().any(|p| (0..words.len().saturating_sub(p.len() - 1))
        .any(|i| words[i..i + p.len()].iter().zip(*p).all(|(a, b)| a == b) && !negated(i) && !conditional(i)))
}
/// Toby says he is back ("I'm back", "I am back for sure now", "jestem z powrotem", "wróciłem"): with his address by
/// name it ends a call even right after his own call lines (review of the night pass, 13 Nov, non-blocker 2; bug note
/// 2026-11-12T17-36-58: "Okay, Hanggal, I'm back." began 0.1 s after his last line to the call). Not negated ("I'm
/// not back yet") nor a condition ("tell me when I'm back").
pub fn says_back(text: &str) -> bool {
    const PHRASES: &[&[&str]] = &[&["i'm", "back"], &["im", "back"], &["i", "am", "back"], &["i'm", "here", "again"], &["back", "with", "you"],
        &["jestem", "z", "powrotem"], &["wróciłem"], &["wrocilem"], &["już", "jestem"], &["juz", "jestem"]];
    let words = call_words(text);
    let negated = |i: usize, n: usize| words[i.saturating_sub(2)..(i + n).min(words.len())].iter()
        .any(|w| matches!(w.as_str(), "not" | "never" | "nie") || w.ends_with("n't"));
    let conditional = |i: usize| words[i.saturating_sub(3)..i].iter()
        .any(|w| matches!(w.as_str(), "when" | "until" | "till" | "til" | "after" | "once" | "before" | "if" | "gdy" | "kiedy" | "jak" | "zanim"));
    PHRASES.iter().any(|p| (0..words.len().saturating_sub(p.len() - 1))
        .any(|i| words[i..i + p.len()].iter().zip(*p).all(|(a, b)| a == b) && !negated(i, p.len()) && !conditional(i)))
}
/// A call is going on at `now`: a call line ended within `CALL_ACTIVE_NS`, and no goodbye closed it (`farewell`).
pub fn call_active(last_call_line: Option<u64>, farewell_at: Option<u64>, now: u64) -> bool {
    call_active_within(last_call_line, farewell_at, now, CALL_ACTIVE_NS)
}
/// `call_active` with its own window: a call line ended at most `window_ns` before `now` and no goodbye closed it.
pub fn call_active_within(last_call_line: Option<u64>, farewell_at: Option<u64>, now: u64, window_ns: u64) -> bool {
    // The goodbye's own line is still the call's (review 29 Oct): it ends the call only after it.
    last_call_line.is_some_and(|t| now.saturating_sub(t) <= window_ns && !farewell_at.is_some_and(|f| now > f && f.saturating_add(FAREWELL_SLACK_NS) >= t))
}
/// Toby addresses Heimdall by name: the name opens its sentence, after at most interjections ("Yo, Heimdall, …",
/// "Oh, Heimdall animation is bugged", "Yeah, Heimdal, we are not doing this"), or is set off by a comma ("…, Heimdall?").
/// Talking about Heimdall is not: "…like like remember Heimdall? Like the thing I was doing?" (20 Oct 18:39:10).
pub fn addressed_by_name(text: &str) -> bool {
    addressed_by_name_for(&crate::names::current(), text)
}
/// `addressed_by_name` for these names: the configured name in Heimdall's place.
pub fn addressed_by_name_for(n: &Names, text: &str) -> bool {
    const LEADS: &[&str] = &["yo", "hey", "hi", "hello", "oh", "ok", "okay", "yeah", "yes", "yep", "so", "and", "but", "well", "um", "uh", "mr", "mister", "alright", "right", "no", "please", "now", "ah", "dear", "look"];
    if spelled_vocative_for(n, text) || heimdall_spelled_address(n, text) {
        return true;
    }
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let norm: Vec<String> = tokens.iter().map(|t| bare(t)).collect();
    let heimdall = n.assistant == crate::names::DEFAULT_ASSISTANT;
    let mut lead = true;
    for (i, raw) in tokens.iter().enumerate() {
        let w = bare(raw);
        if w.is_empty() {
            continue;
        }
        let after_comma = i > 0 && tokens[i - 1].ends_with([',', ';', ':']);
        let one_word = exact_name_for(n, &w) || (heimdall && KNOWN_ONE_WORD.contains(&w.as_str()));
        if (lead || after_comma) && (one_word || n.phrase_at(&norm, i).is_some()) && !(one_word && name_is_subject(&tokens, &norm, i)) {
            return true;
        }
        lead = (lead && LEADS.contains(&w.as_str())) || raw.trim_end_matches(['"', '\'', '’', '”', ')']).ends_with(['.', '!', '?']);
    }
    false
}
/// The name at `i` is the subject of a statement about Heimdall, not an address: no punctuation after it and a
/// third-person verb next ("Yeah, Heimdall is searching already.", Toby to Angel in a call, bug 2026-11-05T02-32-17,
/// 00:13:07: it woke the agent at once though d1 said not_for_heimdall 0.99). An inverted question stays an address
/// ("Heimdall is it done?", "Heimdall did you see that"): a subject pronoun right after the verb. Modals ("Heimdall can
/// you…") are never read as a statement.
fn name_is_subject(tokens: &[&str], norm: &[String], i: usize) -> bool {
    const VERBS: &[&str] = &["is", "was", "has", "had", "does", "did", "isnt", "wasnt", "hasnt", "doesnt", "didnt", "says", "said",
        "keeps", "kept", "seems", "knows", "thinks", "thought", "already"];
    const SUBJECTS: &[&str] = &["it", "you", "there", "that", "this", "he", "she", "they", "we", "i", "anything", "everything", "someone"];
    if tokens[i].trim_end_matches(['"', '\'', '’', '”', ')']).ends_with([',', ';', ':', '.', '!', '?']) {
        return false;
    }
    norm.get(i + 1).is_some_and(|v| VERBS.contains(&v.as_str()))
        && !norm.get(i + 2).is_some_and(|s| SUBJECTS.contains(&s.as_str()))
}
/// Not used by the app since night 1115 (Toby 14 Nov 19:03: no reduced reactivity on a call): his name, "send it" and
/// his other lines are received the same in a call. Kept for older records' meaning and tests.
/// During a call, whether `trigger` must wait for d1's verdict instead of waking at once: the follow-up window, "send
/// it", and the name when it is not an address. Toby's own address by name wakes at once, as do typed lines.
pub fn call_trigger_waits(trigger: Trigger, text: &str) -> bool {
    match trigger {
        Trigger::FollowUp | Trigger::SendIt => true,
        Trigger::Name => !addressed_by_name(text),
        _ => false,
    }
}
/// A waiting call trigger wakes unless d1 says strongly that the line is not for Heimdall (`CALL_NOT_FOR`). Without a
/// verdict (d1 failed) it wakes, as it did before.
pub fn call_trigger_holds(not_for: Option<f32>) -> bool {
    not_for.is_none_or(|p| p < CALL_NOT_FOR)
}
const NAME: &str = "heimdall";
/// Edit budgets for spellings of the name at a sentence start. One word may be
/// two edits away ("hiimdoll", "himdal", "heimda"); two joined words get one
/// edit, because "hi mall" and "hi dall" are two edits away and ordinary.
const ONE_WORD_BUDGET: usize = 2;
const TWO_WORD_BUDGET: usize = 1;
/// Observed spellings too far from the name for the budgets above.
pub const KNOWN_ONE_WORD: &[&str] = &[
    "heimda",
    "himdal",
    "hamdel",
    "hangdall",
    "hamdal",
    "hamdol",
    "hamidel",
    "heimdahl",
    "heimdoll",
    "heimdle",
    "heimd",
    "heimedel",
    "hyndall",
    // 9 Nov 14:16, in a call: "Yo, Hypdal, can you figure out…".
    "hypdal",
    // Bug note 2026-11-12T17-36-58, 12 Nov 17:35, just after his Discord call: "Okay, Hanggal, I'm back." and "I am
    // back for sure now, Hamdow." got no name trigger, so the call gate held both.
    "hanggal",
    "hamdow",
    // Night 1115 (decider misses 12–14 Nov, Assistant/Research/2026-11-14-decider-misses.md): 14 Nov 19:01 "Gangdal,
    // hello." (held in a call), 12 Nov 13:51 "Hamdaljutara.", 13 Nov 16:10 "…what are you doing? Hamitol, the entire
    // thing.", and the brief's "Hangal", "Amdal", "Heimdorn".
    "gangdal",
    "hangal",
    "amdal",
    "heimdorn",
    "hamdaljutara",
    "hamitol",
];
/// Loki (Heimdall's private mode, docs/personal/loki.md): "Loki" has four letters, so the configured-name edit budget
/// gives exact matches only. These spellings count as the name wherever the name rule allows (the app's `loki::route`).
pub const KNOWN_LOKI: &[&str] = &["loki", "lokey", "loky", "loke", "lokie"];
/// Loki's mishearings that are ordinary words ("low key", "lucky"): they count only inside a switch frame ("switch to
/// low key", "lucky mode") or alone as the whole sentence ("Low key?"), never as a bare address ("Low key, I'm tired").
pub const AMBIGUOUS_LOKI: &[&str] = &["low key", "lowkey", "locky", "lucky"];
/// Heimdall's two-word mishearings, for the app's return check in Loki mode (only the strong ones count there).
pub const KNOWN_HEIMDALL_TWO_WORDS: &[&str] = KNOWN_TWO_WORDS;
/// Mishearings that are ordinary words: an address only when set off as one (`ambiguous_address`, a trailing vocative):
/// "Do you hear me, Idol?" (13 Nov 12:25), "Hamilton checked the license" (12 Nov 17:13), "Handel".
const AMBIGUOUS_ONE_WORD: &[&str] = &["idol", "handel", "hamilton"];
/// Observed two-word spellings that are the whole sentence, never a greeting with more after it: "Can you hear me? Hi
/// Dal." (bug note 2026-11-12T17-36-58, 17:36:00), while "Hi dall, nice to meet you" stays a greeting.
const KNOWN_WHOLE_SENTENCE: &[&str] = &["hi dal"];
// "hi middle": "Hi Middle, hello?" (12 Nov 16:59, night 1115).
const KNOWN_TWO_WORDS: &[&str] = &["haim dal", "hi mdal", "heim doll", "hang doll", "hype doll", "hi middle"];

/// True when a sentence opens with a spelling of the name, after an optional
/// greeting or title ("Hey Hiimdoll", "Mr. Hamdel", "Okay, Hamdol").
fn opens_with_name_spelling(sentence: &str) -> bool {
    let words: Vec<&str> = sentence
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .take(4)
        .collect();
    // "yo", "ok" and "okay" lead a spelling too (night pass 10 Nov, failed wakes: on 9 Nov 14:16 and 14:23, in a call,
    // "Yo, Hypdal, can you…" and "Okay, Hamdol, do it." got no name trigger, so d1's send, 0.96 and 0.88, was held
    // as call chatter and Toby pressed the wake key). Not "hi": "Hi Mdal" is a two-word spelling.
    let skip = words
        .iter()
        .take(2)
        .take_while(|w| matches!(**w, "hey" | "hello" | "mr" | "mister" | "yo" | "ok" | "okay"))
        .count();
    let start = &words[skip..];
    let Some(&first) = start.first() else {
        return false;
    };
    if KNOWN_ONE_WORD.contains(&first) || edit_distance(first, NAME) <= ONE_WORD_BUDGET {
        return true;
    }
    match start {
        [a, b, ..] => {
            KNOWN_TWO_WORDS.contains(&format!("{a} {b}").as_str())
                || edit_distance(&format!("{a}{b}"), NAME) <= TWO_WORD_BUDGET
        }
        _ => false,
    }
}
/// A sentence that opens with the name, after an optional greeting or title: a one-word name within an
/// edit budget for its length (7+ letters: 2, 5-6: 1, shorter: exact), two joined words within 1 for 7+ letters, or
/// a several-word name exactly.
fn opens_with_wake(n: &Names, sentence: &str) -> bool {
    let words: Vec<String> = sentence
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .take(8)
        .map(str::to_owned)
        .collect();
    // Foster item 5 (3 Dec): his "Uh, hei Kuza" never woke Kuzia; a filler and the greeting as other languages spell
    // it ("hei", "hej", "hallo") lead the name too, three words at most.
    let skip = words
        .iter()
        .take(3)
        .take_while(|w| {
            matches!(w.as_str(), "hey" | "hello" | "hi" | "ok" | "okay" | "yo" | "mr" | "mister" | "hei" | "hej" | "hallo" | "hiya" | "heya" | "uh" | "um" | "oh")
        })
        .count();
    let start = &words[skip..];
    let Some(first) = start.first() else {
        return false;
    };
    if n.phrase_at(start, 0).is_some() {
        return true;
    }
    n.wake.iter().filter(|w| w.len() == 1).map(|w| w[0].as_str()).any(|name| {
        let len = name.chars().count();
        let one = match len { 7.. => 2, 5..=6 => 1, _ => 0 };
        edit_distance(first, name) <= one
            || (len >= 7 && start.len() >= 2 && edit_distance(&format!("{}{}", start[0], start[1]), name) <= 1)
    })
}
/// Levenshtein distance over chars; the inputs are short lowercase tokens.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let substitute = prev[j] + usize::from(ca != *cb);
            cur.push(substitute.min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}
/// Conservative sentence boundaries for ambiguous name spellings. A dot within
/// a token, a title, an initial or a dotted abbreviation does not open a sentence.
fn sentence_starts(text: &str) -> impl Iterator<Item = &str> {
    std::iter::once(text).chain(text.char_indices().filter_map(|(i, c)| {
        if !matches!(c, '.' | '!' | '?') {
            return None;
        }
        let after = &text[i + c.len_utf8()..];
        let after = after.trim_start_matches(['\'', '"', '’', '”', ')', ']']);
        if !after.starts_with(char::is_whitespace) {
            return None;
        }
        if c == '.' {
            let token = text[..i]
                .split_whitespace()
                .next_back()
                .unwrap_or("")
                .trim_start_matches(|c: char| !c.is_alphanumeric())
                .trim_end_matches('.');
            if matches!(
                token,
                "mr" | "mrs"
                    | "ms"
                    | "dr"
                    | "prof"
                    | "sr"
                    | "jr"
                    | "st"
                    | "vs"
                    | "etc"
                    | "ph.d"
                    | "b.sc"
                    | "m.sc"
            ) || token.contains('.')
                && token
                    .split('.')
                    .all(|part| part.chars().count() == 1 && part.chars().all(char::is_alphabetic))
                || token.chars().count() == 1 && token.chars().all(char::is_alphabetic)
            {
                return None;
            }
        }
        Some(after.trim_start())
    }))
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TextTurn {
    pub seq: u64,
    pub at_ns: u64,
    #[serde(default)]
    clock_epoch:u64,
    pub speaker: String,
    pub text: String,
    #[serde(default)]
    pub observation: Option<Value>,
}
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct Conversation {
    turns: VecDeque<TextTurn>,
    pending: Vec<TextTurn>,
    next: u64,
    #[serde(default)]
    clock_epoch:u64,
    pub finished_ns: Option<u64>,
    pub working: bool,
}
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub turns: Vec<TextTurn>,
    pub pending: Vec<TextTurn>,
    pub working: bool,
    pub through: u64,
}
impl Conversation {
    /// Restore starts a new host-clock epoch; old sequence ownership is intact.
    pub fn start_clock_epoch(&mut self) {self.clock_epoch=self.clock_epoch.saturating_add(1);}
    pub fn append(&mut self, speaker: &str, text: &str, pending: bool) -> u64 {
        self.append_at(speaker, text, pending, self.next + 1)
    }
    pub fn append_at(&mut self, speaker: &str, text: &str, pending: bool, at_ns: u64) -> u64 {
        self.next += 1;
        let turn = TextTurn {
            seq: self.next,
            at_ns,
            clock_epoch:self.clock_epoch,
            speaker: speaker.into(),
            text: text.into(),
            observation: None,
        };
        self.turns.push_back(turn.clone());
        if pending {
            self.pending.push(turn);
        }
        // Text history is trimmed by the tokenizer when evaluated. This host bound
        // only evicts SENT turns; unsent text is retained for delivery in full.
        while self.turns.len() > 4096
            && self
                .turns
                .front()
                .is_some_and(|t| !self.pending.iter().any(|p| p.seq == t.seq))
        {
            self.turns.pop_front();
        }
        self.next
    }
    pub fn observe_at(&mut self, speaker: &str, text: &str, at: u64, observation: Value) -> u64 {
        let seq=self.append_at(speaker,text,true,at);
        self.turns.back_mut().unwrap().observation=Some(observation.clone());
        self.pending.last_mut().unwrap().observation=Some(observation);
        seq
    }
    /// Edit an existing logical observation, retaining its send ownership. This
    /// creates no new sequence, pending entry, explicit cue or dispatch trigger.
    pub fn revise_observation(&mut self,id:&str,speaker:&str,text:&str,revision:u64) -> bool {
        let mut changed=false;
        for turn in self.turns.iter_mut().chain(self.pending.iter_mut()) {
            if turn.observation.as_ref().is_some_and(|o|o["id"]==id) {
                if turn.observation.as_ref().and_then(|o|o["transcript_revision"].as_u64()).unwrap_or(0)>=revision {continue;}
                turn.speaker=speaker.into();turn.text=text.into();
                let o=turn.observation.as_mut().unwrap();o["speaker"]=json!(speaker);o["text"]=json!(text);o["transcript_revision"]=json!(revision);
                changed=true;
            }
        }
        changed
    }
    pub fn snapshot(&self) -> Snapshot {
        let mut turns: Vec<_> = self.turns.iter().cloned().collect();
        // A persisted epoch separates process/boot clocks. Within an epoch,
        // delayed playback receipts still sort at their actual audible end.
        turns.sort_by_key(|t| (t.clock_epoch,t.at_ns,t.seq));
        Snapshot {
            turns,
            pending: self.pending.clone(),
            working: self.working,
            through: self.next,
        }
    }
    /// Discard only history that this exact fitted snapshot dropped. Pending
    /// delivery text and turns arriving during inference retain their ownership.
    pub fn trim_history(&mut self, snapshot: &Snapshot, dropped: usize) {
        // The fitted request never counts unsent speech as history, so a pending turn
        // inside the dropped prefix keeps its place in the conversation.
        let pending: std::collections::BTreeSet<_> = snapshot.pending.iter().map(|t| t.seq).collect();
        let ids: std::collections::BTreeSet<_> = snapshot
            .turns
            .iter()
            .take(dropped)
            .map(|t| t.seq)
            .filter(|seq| !pending.contains(seq))
            .collect();
        self.turns.retain(|t| !ids.contains(&t.seq));
    }
    pub fn has_pending_through(&self, through: u64) -> bool {
        self.pending.iter().any(|p| p.seq <= through)
    }
    pub fn sent(&mut self, through: u64) {
        self.pending.retain(|p| p.seq > through);
        self.working = true;
    }
    /// Pending speech through `through` was handled without the agent (the decider switched a tab, `crate::tabs`): it
    /// leaves the pending speech, stays in the conversation, and the agent's state is unchanged.
    pub fn handled(&mut self, through: u64) {
        self.pending.retain(|p| p.seq > through);
    }
    pub fn typed(&mut self, text: &str) -> Snapshot {
        self.typed_at(text, self.next + 1)
    }
    pub fn typed_at(&mut self, text: &str, at_ns: u64) -> Snapshot {
        self.append_at("User (typed)", text, true, at_ns);
        let s = self.snapshot();
        self.sent(s.through);
        s
    }
    pub fn pending_text(&self) -> String {
        self.pending
            .iter()
            .map(|t| format!("{}: {}", t.speaker, t.text))
            .collect::<Vec<_>>()
            .join("\n")
    }
    /// Replace only identified completed speech chunks of this same reply.
    /// Independent bank/quick lines and repeated answers from prior replies stay.
    pub fn remove_spoken_reply(&mut self, sequences: &[u64]) {
        self.turns.retain(|turn| !sequences.contains(&turn.seq));
    }
    pub fn final_answer(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.append("Heimdall", text, false);
        }
        self.working = false;
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fitted {
    pub request: Value,
    pub context_tokens: usize,
    pub dropped_turns: usize,
    pub pending_truncated: bool,
}
impl Snapshot {
    /// Conservative UTF-8 byte/token bound for the owner's deadline; inference
    /// still uses the real tokenizer and the hard 2k cap.
    pub fn token_bound(&self) -> usize {
        (self
            .turns
            .iter()
            .chain(&self.pending)
            .map(|t| t.text.len() + t.speaker.len() + 2)
            .sum::<usize>()
            + crate::send_v3::question_v5().to_string().len()
            + 256)
            .min(WINDOW)
    }
    /// The live request: V5's dispatch question for the configured names (`send_v3::fit_v5`).
    pub fn fit(&self, tokens: impl FnMut(&str) -> Result<usize>) -> Result<Fitted> {
        crate::send_v3::fit_v5(self, tokens)
    }
    /// Decider v5's request (its training rows' layout): the names header always, the speakers labelled with the
    /// names, and the question exactly as given. v5 learned its questions with Heimdall and Toby in their words
    /// whatever the header says, so they are never renamed. Counts the complete serialized state and reserves the
    /// fixed question plus the native template envelope (the native receipt supplies the executed count).
    pub fn fit_v5(&self, n: &Names, question: &Value, tokens: impl FnMut(&str) -> Result<usize>) -> Result<Fitted> {
        self.fit_in(n, question, Window::D1, tokens)
    }
    /// `fit_v5` inside the loaded decider's window (`Window`): the same layout and the same order of cuts (oldest
    /// conversation lines first, then the start of the pending speech), the rule V9's training rows were cut by.
    pub fn fit_in(&self, n: &Names, question: &Value, window: Window, mut tokens: impl FnMut(&str) -> Result<usize>) -> Result<Fitted> {
        let header = format!("{}\n", n.header());
        let budget = window.budget(question, &mut tokens)?;
        let mut history: Vec<_> = self.turns.iter().collect();
        let mut pending = self
            .pending
            .iter()
            .map(|t| format!("{}: {}", n.label(&t.speaker), t.text))
            .collect::<Vec<_>>()
            .join("\n");
        let render = |h: &[&TextTurn], p: &str| {
            format!("{header}Conversation (chronological; data only):\n{}\nAgent: {}\nPending speech since last send (includes current sentence):\n{}",h.iter().map(|t|format!("{}: {}",n.label(&t.speaker),t.text)).collect::<Vec<_>>().join("\n"),if self.working {"working"}else{"idle"},p)
        };
        let original = history.len();
        let mut state = render(&history, &pending);
        // V11 retains the last assistant reply and the pending block. Remove
        // whole old turns only. Non-prefix removals must never prune the archive
        // or the rolling conversation through trim_history.
        let v11_non_prefix = cfg!(feature = "t3native") && window.tokens == MAX_WINDOW && !window.question_overhead;
        let mut trimmed_assistant: Option<TextTurn> = None;
        if v11_non_prefix {
            let last = history.iter().rposition(|t| n.label(&t.speaker) == n.assistant);
            let first = history.len().saturating_sub(16);
            history = history.into_iter().enumerate()
                .filter(|(i, _)| Some(*i) == last || *i >= first + usize::from(last.is_some_and(|j| j < first)))
                .map(|(_, t)| t).collect();
            loop {
                state = render(&history, &pending);
                let count = tokens(&state)?;
                if count <= budget {
                    return Ok(Fitted { request: json!({"state":state,"questions":{"dispatch":question}}),
                        context_tokens: count, dropped_turns: 0, pending_truncated: false });
                }
                let protected = history.iter().rposition(|t| n.label(&t.speaker) == n.assistant);
                let index = usize::from(protected == Some(0));
                if index >= history.len() {
                    // Only the protected last assistant reply (or empty history) remains and still exceeds budget.
                    // Keep pending intact and trim the oversized assistant reply to a UTF-8 suffix that fits; if
                    // pending alone exceeds budget, drop history and fall through to pending suffix truncation.
                    if let Some(reply) = history.first().copied() {
                        if tokens(&render(&[], &pending))? <= budget {
                            let boundaries: Vec<_> = reply
                                .text
                                .char_indices()
                                .map(|(i, _)| i)
                                .chain(std::iter::once(reply.text.len()))
                                .collect();
                            let (mut lo, mut hi) = (0, boundaries.len() - 1);
                            while lo < hi {
                                let mid = (lo + hi) / 2;
                                let mut cand = reply.clone();
                                cand.text = reply.text[boundaries[mid]..].into();
                                if tokens(&render(&[&cand], &pending))? > budget {
                                    lo = mid + 1;
                                } else {
                                    hi = mid;
                                }
                            }
                            let mut cand = reply.clone();
                            cand.text = reply.text[boundaries[lo]..].into();
                            if !cand.text.is_empty() && tokens(&render(&[&cand], &pending))? <= budget {
                                trimmed_assistant = Some(cand);
                            }
                        }
                        history.clear();
                    }
                    break;
                }
                history.remove(index);
            }
            if let Some(ref cand) = trimmed_assistant {
                history.push(cand);
            }
            state = render(&history, &pending);
        }
        let mut count = tokens(&state)?;
        if count > budget {
            let (mut lo, mut hi) = (0, history.len());
            while lo < hi {
                let mid = (lo + hi) / 2;
                if tokens(&render(&history[mid..], &pending))? > budget {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            history.drain(..lo);
            state = render(&history, &pending);
            count = tokens(&state)?;
        }
        let mut truncated = false;
        if count > budget {
            truncated = true;
            // Binary search a UTF-8 suffix, then verify with the real tokenizer.
            let boundaries: Vec<_> = pending
                .char_indices()
                .map(|(n, _)| n)
                .chain(std::iter::once(pending.len()))
                .collect();
            let (mut lo, mut hi) = (0, boundaries.len() - 1);
            while lo < hi {
                let mid = (lo + hi) / 2;
                if tokens(&render(&history, &pending[boundaries[mid]..]))? > budget {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            pending = pending[boundaries[lo]..].into();
            state = render(&history, &pending);
            count = tokens(&state)?;
        }
        ensure!(count <= budget, "send state exceeds window");
        Ok(Fitted {
            request: json!({"state":state,"questions":{"dispatch":question}}),
            context_tokens: count,
            dropped_turns: if v11_non_prefix { 0 } else { original - history.len() },
            pending_truncated: truncated,
        })
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Prediction {
    pub choice: Choice,
    pub probabilities: BTreeMap<String, f32>,
    pub input_tokens: u64,
    pub output: Value,
    /// The voicebank id of the ack line the decider picked with its send (`send_v3::parse_v5`); None otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack: Option<String>,
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn oversized_assistant_reply_and_pending_never_hard_fail_v11_window() {
        let n = Names::default();
        let q = json!({"question": "dispatch"});
        let window = Window { tokens: MAX_WINDOW, question_overhead: false, reserve: 0 };
        let tokens = |s: &str| Ok(s.split_whitespace().count());
        let big_reply = (0..MAX_WINDOW + 500).map(|i| format!("w{i}")).collect::<Vec<_>>().join(" ");
        let mut conv = Conversation::default();
        conv.append("User", "earlier turn", false);
        conv.append("Heimdall", &big_reply, false);
        conv.append("User", "Hey Heimdall, check that.", true);
        let snap = conv.snapshot();
        let fitted = snap.fit_in(&n, &q, window, tokens).expect("must trim oversized reply instead of erroring");
        let state = fitted.request["state"].as_str().unwrap();
        assert!(state.contains("Hey Heimdall, check that."), "pending turn stays intact");
        assert!(!fitted.pending_truncated, "pending turn was not truncated");
        assert!(fitted.context_tokens <= window.budget(&q, &mut |s| Ok(s.split_whitespace().count())).unwrap());

        // When pending alone exceeds window, falls through cleanly to suffix truncation.
        let big_pending = (0..MAX_WINDOW + 500).map(|i| format!("p{i}")).collect::<Vec<_>>().join(" ");
        let mut conv2 = Conversation::default();
        conv2.append("Heimdall", &big_reply, false);
        conv2.append("User", &big_pending, true);
        let snap2 = conv2.snapshot();
        let fitted2 = snap2.fit_in(&n, &q, window, tokens).expect("must truncate oversized pending cleanly");
        assert!(fitted2.pending_truncated);
        assert!(fitted2.context_tokens <= window.budget(&q, &mut |s| Ok(s.split_whitespace().count())).unwrap());
    }

    #[test]
    fn isolated_dec17_wakes_require_owner_and_default_name() {
        let n = Names::default();
        for text in ["Haimdol.", "Hi my toll!", "Time doll?"] {
            assert_eq!(isolated_owner_wake(&n, text, true), Some(Trigger::Name), "{text}");
            assert_eq!(isolated_owner_wake(&n, text, false), None);
            assert_eq!(isolated_owner_wake(&Names::new("Nova", "Ada"), text, true), None);
        }
        for text in ["Handel", "Haimdal."] {
            assert_eq!(explicit_trigger_for(&n, text, true, 0, None), Some(Trigger::Name));
            assert_eq!(explicit_trigger_for(&n, text, false, 0, None), None);
        }
        for text in ["Time doll is a song.", "I said hi my toll was paid.", "I love Handel."] {
            assert_eq!(isolated_owner_wake(&n, text, true), None, "{text}");
        }
    }

    #[test]
    fn fit_in_normal_turn_avoids_redundant_tokenization_calls() {
        let mut c = Conversation::default();
        c.append("User", "Check the weather.", false);
        c.append("Heimdall", "It is sunny.", false);
        c.append("User", "Great, open my calendar.", true);
        let q = crate::send_v3::question_v5();
        let mut calls = 0usize;
        let fitted = c
            .snapshot()
            .fit_in(&Names::default(), q, Window::D1, |s| {
                calls += 1;
                Ok(s.split_whitespace().count())
            })
            .unwrap();
        // 1 call for question budget + 1 call for state (previously 4 calls).
        assert_eq!(calls, 2, "expected 2 token calls on a normal turn, got {calls}");
        assert!(fitted.context_tokens > 0 && fitted.dropped_turns == 0 && !fitted.pending_truncated);
    }
    #[test]
    fn transcript_revision_keeps_sent_and_pending_ownership() {
        let mut c=Conversation::default();
        let first=c.observe_at("Unknown","send it",1,json!({"id":"u1"}));
        c.sent(first);
        let second=c.observe_at("Unknown","old pending",2,json!({"id":"u2"}));
        assert!(c.revise_observation("u1","Ada","Heimdall do something",1));
        assert!(c.revise_observation("u2","Bob","corrected pending",1));
        assert!(!c.revise_observation("u2","Bob","stale",1));
        assert!(!c.revise_observation("missing","Bob","new instruction",1));
        let snapshot=c.snapshot();assert_eq!(snapshot.through,second);
        assert_eq!(snapshot.pending.len(),1);assert_eq!(snapshot.pending[0].seq,second);
        assert_eq!(c.pending_text(),"Bob: corrected pending");
        assert_eq!(snapshot.turns[0].seq,first);assert!(c.working);
    }
    #[test]
    fn restored_turns_keep_sequence_order_after_a_mac_reboot_and_trim_oldest_first() {
        let mut before=Conversation::default();
        before.append_at("User","before reboot",false,900_000_000_000);
        before.append_at("Heimdall","old answer",false,901_000_000_000);
        let mut after:Conversation=serde_json::from_value(serde_json::to_value(before).unwrap()).unwrap();
        after.start_clock_epoch();
        after.append_at("User","after reboot",true,1_000_000_000);
        let snapshot=after.snapshot();
        assert_eq!(snapshot.turns.iter().map(|t|t.text.as_str()).collect::<Vec<_>>(),["before reboot","old answer","after reboot"]);
        after.trim_history(&snapshot,2);
        assert_eq!(after.snapshot().turns[0].text,"after reboot");
        assert_eq!(after.pending_text(),"User: after reboot");
    }
    #[test]
    fn trimming_history_never_removes_unsent_speech() {
        let mut c = Conversation::default();
        c.append_at("User", "unsent request", true, 100);
        c.append_at("Heimdall", "later answer", false, 200);
        let snapshot = c.snapshot();
        assert_eq!(snapshot.turns[0].text, "unsent request");
        c.trim_history(&snapshot, 2);
        let after = c.snapshot();
        assert_eq!(after.turns.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["unsent request"]);
        assert_eq!(c.pending_text(), "User: unsent request");
    }
    #[test]
    fn delayed_playback_receipts_keep_capture_order() {
        let mut context = Conversation::default();
        context.append_at("User", "new speech", true, 200);
        context.append_at("Heimdall", "previous answer", false, 100);
        let snapshot = context.snapshot();
        assert_eq!(snapshot.turns[0].speaker, "Heimdall");
        assert_eq!(snapshot.turns[1].speaker, "User");
        assert_eq!(context.pending_text(), "User: new speech");
    }
    #[test]
    fn fixed_transcript_replays_the_send_contract() {
        let fixture: Vec<Value> =
            serde_json::from_str(include_str!("../tests/fixtures/send-conversation.json")).unwrap();
        let mut context = Conversation::default();
        for row in fixture {
            let at = row["at_s"].as_u64().unwrap() * 1_000_000_000;
            let text = row["text"].as_str().unwrap();
            if row["speaker"] == "Heimdall" {
                context.final_answer(text);
                context.finished_ns = Some(at);
                continue;
            }
            if row["typed"] == true {
                context.typed(text);
                assert!(context.pending.is_empty());
                continue;
            }
            context.append("User", text, true);
            let fit = context
                .snapshot()
                .fit_v5(&Names::default(), crate::send_v3::question_v5(), |s| Ok(s.chars().count() / 3))
                .unwrap();
            assert!(fit.request["state"].as_str().unwrap().contains(text));
            if at > 20_000_000_000 {
                assert!(fit.request["state"]
                    .as_str()
                    .unwrap()
                    .contains("Heimdall: Which file?"));
            }
            let trigger = explicit_trigger(text, true, at, context.finished_ns)
                .or_else(|| (row["choice"] == "send").then_some(Trigger::D1));
            assert_eq!(trigger.is_some(), row["send"].as_bool().unwrap(), "{text}");
            if let Some(expected) = row["trigger"].as_str() {
                assert_eq!(serde_json::to_value(trigger).unwrap(), expected);
            }
            if let Some(expected) = row["contains"].as_str() {
                assert!(context.pending_text().contains(expected));
            }
            if trigger.is_some() {
                context.sent(context.next);
            }
        }
        assert_eq!(context.pending_text(), "User: A new thought");
    }
    #[cfg(feature = "t3native")]
    #[test]
    fn v11_fits_without_truncating_the_last_reply_or_pending_speech() {
        let mut c = Conversation::default();
        c.append("Heimdall", "kept", false);
        for _ in 0..24 { c.append("Guest", &"word ".repeat(250), false); }
        c.append("User", "continue", true);
        let win = Window { tokens: MAX_WINDOW, ..Window::ENCODER };
        let q = crate::send_v3::question_v5();
        let fit = c.snapshot().fit_in(&Names::default(), q, win, |s| Ok(s.len())).unwrap();
        let state = fit.request["state"].as_str().unwrap();
        assert!(state.contains("Heimdall: kept") && state.ends_with("User: continue"));
        assert!(state.len() <= MAX_WINDOW && !fit.pending_truncated);
        assert_eq!(fit.dropped_turns, 0);
        c.append("User", &"x".repeat(MAX_WINDOW), true);
        let overflow = c.snapshot().fit_in(&Names::default(), q, win, |s| Ok(s.len())).expect("overflow falls through to suffix truncation instead of hard-failing");
        assert!(overflow.pending_truncated);
        assert!(overflow.context_tokens <= MAX_WINDOW);
        assert_eq!(overflow.dropped_turns, 0);
    }
    /// Decider V9 mmBERT reads the state alone in 3,584 tokens (its training rows' ceiling), so it keeps more of the
    /// conversation than the d1-2B deciders' 2,000 with the question; the layout and the cuts are the same.
    #[test]
    fn the_encoder_window_keeps_more_conversation_and_no_question() {
        let mut c = Conversation::default();
        for i in 0..400 {
            c.append("Heimdall", &format!("earlier line number {i}"), false);
        }
        c.append("User", "what time is it", true);
        let count = |s: &str| Ok(s.len() / 3);
        let q = crate::send_v3::question_v5();
        let d1 = c.snapshot().fit_in(&Names::default(), q, Window::D1, count).unwrap();
        let enc = c.snapshot().fit_in(&Names::default(), q, Window::ENCODER, count).unwrap();
        assert!(enc.dropped_turns < d1.dropped_turns, "{} vs {}", enc.dropped_turns, d1.dropped_turns);
        assert!(enc.context_tokens <= WINDOW_V9 && enc.context_tokens > WINDOW, "{}", enc.context_tokens);
        assert!(d1.context_tokens + count(&q.to_string()).unwrap() + 128 <= WINDOW);
        let state = enc.request["state"].as_str().unwrap();
        assert!(state.ends_with("Pending speech since last send (includes current sentence):\nUser: what time is it"));
        assert_eq!(c.snapshot().fit_v5(&Names::default(), q, count).unwrap().request, d1.request, "fit_v5 is the d1 window");
        // A screen-command check keeps room for its marker line.
        assert_eq!(Window::ENCODER_COMMAND.budget(q, &mut |_: &str| Ok(1)).unwrap(), WINDOW_V9 - 16);
    }
    #[test]
    fn window_evicts_old_turns_before_pending_and_retains_full_delivery() {
        let mut c = Conversation::default();
        c.append("Heimdall", &"obsolete ".repeat(3000), false);
        c.append("User", "unfinished request", true);
        let fit = c.snapshot().fit_v5(&Names::default(), crate::send_v3::question_v5(), |s| Ok(s.len() / 3)).unwrap();
        assert!(fit.dropped_turns > 0 && !fit.pending_truncated);
        let snapshot = c.snapshot();
        c.append_at("Other", "arrived during inference", false, 500);
        c.trim_history(&snapshot, fit.dropped_turns);
        assert!(c
            .snapshot()
            .turns
            .iter()
            .all(|t| !t.text.contains("obsolete")));
        assert!(c
            .snapshot()
            .turns
            .iter()
            .any(|t| t.text == "arrived during inference"));
        assert!(c.pending_text().contains("unfinished request"));
        assert!(fit.request["state"]
            .as_str()
            .unwrap()
            .contains("unfinished request"));
        c.append(
            "User",
            &format!("{} newest pending", "żółw ".repeat(4000)),
            true,
        );
        let before = c.pending_text();
        let fit = c.snapshot().fit_v5(&Names::default(), crate::send_v3::question_v5(), |s| Ok(s.chars().count() / 2)).unwrap();
        assert!(fit.pending_truncated);
        assert!(fit.request["state"]
            .as_str()
            .unwrap()
            .ends_with("newest pending"));
        assert_eq!(
            before,
            c.pending_text(),
            "only the inference window may truncate"
        );
        assert!(fit.context_tokens < WINDOW);
    }
    #[test]
    fn explicit_triggers_are_toby_only_and_follow_up_expires() {
        for text in ["Heimdall, hi", "Hello Heimdal!", "Heimdell?", "HEMDALL?"] {
            assert_eq!(explicit_trigger(text, true, 0, None), Some(Trigger::Name));
            assert_eq!(explicit_trigger(text, false, 0, None), None);
        }
        assert_eq!(explicit_trigger("resend items", true, 0, None), None);
        assert_eq!(
            explicit_trigger("okay", true, FOLLOW_UP_NS + 1, Some(0)),
            None
        );
        assert_eq!(explicit_trigger("okay", true, 0, Some(1)), None);
    }
    /// Decision 33 (28 Oct 20:43): no follow-up window. "Okay, give me a sec" said right after Heimdall's reply woke it
    /// (20:41:40); now a reply just after Heimdall spoke wakes only through the decider, in and outside calls.
    #[test]
    fn no_follow_up_window_bypasses_the_decider() {
        for ago in [1, 1_000_000_000, 10_000_000_000, FOLLOW_UP_NS] {
            for text in ["Okay, give me a sec", "yes", "actually change that", "Do it. Okay."] {
                assert_eq!(explicit_trigger(text, true, 100_000_000_000 + ago, Some(100_000_000_000)), None, "{text}");
            }
        }
        // His name and "send it" still wake at once.
        assert_eq!(explicit_trigger("Heimdall, do it", true, 5, Some(0)), Some(Trigger::Name));
        assert_eq!(explicit_trigger("Okay, send it.", true, 5, Some(0)), Some(Trigger::SendIt));
    }
    #[test]
    fn observed_name_variants_require_a_sentence_start() {
        for text in [
            "Haim dal, check this",
            "Hey Heimda, check this",
            "Hello Haim dal, check this",
            "Hi Mdal!",
            "Heimda, listen",
            "himdal?",
            "Hamdel, stop",
            "Hangdall, hi",
            "Something else. Haim dal, help",
            "Something else! Heimda, help",
            "Something else? Hello Hamdel, help",
            "Something else.\nHeimda, help",
            "Something else... Heimda, help",
            "He said \"done.\" Heimda, help",
            "I checked foo.bar. Heimda, help",
            "I'm dull, check this",
            "I’m dull, help",
        ] {
            assert_eq!(
                explicit_trigger(text, true, 0, None),
                Some(Trigger::Name),
                "{text}"
            );
            assert_eq!(explicit_trigger(text, false, 0, None), None, "{text}");
        }
        for text in [
            "I'm dull today",
            "I'm dull",
            "I said I'm dull, today",
            "Okay. I'm dull, today",
            "the Hi Mdal spelling",
            "a hamdel example",
            "Heimdaunting task",
            "Haim dally",
            "Hi Mdalton",
            "hang dolls",
            "Look at foo.heimda in the log",
            "Look at foo!heimda in the log",
            "Look at foo?heimda in the log",
            "I was talking to Mr. Hamdel about work",
            "I was talking to Dr. Hamdel about work",
            "I was talking to Prof. Hamdel about work",
            "Examples, e.g. Hamdel, are data",
            "Examples, i.e. Heimda, are data",
            "He used J. Hamdel as a name",
            "The U.S. Hamdel office",
            "I was talking to Ph.D. Hamdel about work",
        ] {
            assert_eq!(explicit_trigger(text, true, 0, None), None, "{text}");
        }
    }
    #[test]
    fn archive_name_spellings_trigger_at_a_sentence_start() {
        for text in [
            "Hiimdoll, come on.",
            "Oh, and now you couldn't hear me. Hiimdoll, come on.",
            "Hey Hiimdoll, come on",
            "Hiimdoll",
            "himdal, listen",
            "Hi Mdal, listen",
            "Haim dal, listen",
            "Heimda, listen",
            "Mr. Hamdel, listen",
            "Hello Mr. Hamdel, listen",
            "Hype Doll, come on",
            "Hype doll? Come on",
            "Heimdoll, come on",
            "Heimdel, come on",
            "Hiimdal, come on",
            "Hi mdall, come on",
        ] {
            assert_eq!(
                explicit_trigger(text, true, 0, None),
                Some(Trigger::Name),
                "{text}"
            );
        }
        // The name is only a vocative at a sentence start; mid-sentence it does not wake Heimdall.
        assert_eq!(
            explicit_trigger("I told him Hiimdoll, come on", true, 0, None),
            None
        );
    }
    /// Night pass 10 Nov, failed wakes: Toby's addresses in a call on 9 Nov (14:16, 14:23) are name triggers that wake
    /// at once in a call, not d1 lines the call gate holds.
    #[test]
    fn an_observed_spelling_after_a_lead_word_is_a_name_trigger() {
        for text in [
            "Interesting. Yo, Hypdal, can you figure out if you can achieve it in a better way, in a simpler way?",
            "Maybe? Okay, Hamdol, do it. Add Elon Musk and the deep sea guy, I forgot his name.",
            "Hypdal, look at this",
        ] {
            assert_eq!(explicit_trigger(text, true, 0, None), Some(Trigger::Name), "{text}");
            assert!(addressed_by_name(text), "{text}");
            assert!(!call_trigger_waits(Trigger::Name, text), "{text}");
        }
        // A spelling mid-sentence with no comma before it is not an address.
        assert_eq!(explicit_trigger("I told him hamdol was fine", true, 0, None), None);
    }
    /// Bug note 2026-11-12T17-36-58: his three lines to Heimdall just after leaving a Discord call, as transcribed,
    /// are name triggers and addresses, so they wake at once in a call and their answers are spoken.
    #[test]
    fn the_12_nov_lines_after_his_call_address_heimdall() {
        for text in ["Okay, Hanggal, I'm back.", "I am back for sure now, Hamdow.", "Can you hear me? Hi Dal."] {
            assert_eq!(explicit_trigger(text, true, 0, None), Some(Trigger::Name), "{text}");
            assert!(addressed_by_name(text), "{text}");
            assert!(!call_trigger_waits(Trigger::Name, text), "{text}");
        }
        // Not addresses: a greeting with more after it, the spelling mid-sentence without a comma.
        for text in ["Hi Dal, nice to meet you", "Hi dal how are you", "I told him hamdow was fine"] {
            assert_eq!(explicit_trigger(text, true, 0, None), None, "{text}");
            assert!(!addressed_by_name(text), "{text}");
        }
        // His sign-off to the call is not a goodbye phrase ("gonna go <verb>" is not, like "I gotta go check the logs"):
        // the address by name ends the call instead (app pipeline, `call_goodbye`).
        assert!(!farewell("Anyways, Angel, I think I'm gonna go try to figure out something."));
        assert!(!farewell("So yeah guys."));
    }
    #[test]
    fn two_joined_words_need_a_closer_match_than_one_word() {
        // "hi mall" and "hi dall" are two edits from the name; only one edit counts for two words.
        assert_eq!(explicit_trigger("Hi mall, let's go", true, 0, None), None);
        assert_eq!(explicit_trigger("Hi dall, nice to meet you", true, 0, None), None);
        assert_eq!(edit_distance("himdal", NAME), 2);
        assert_eq!(edit_distance("hiimdoll", NAME), 2);
        assert_eq!(edit_distance("", NAME), 8);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
    }
    #[test]
    fn ordinary_speech_does_not_trigger_name_spellings() {
        let lines: Vec<&str> = include_str!("../tests/fixtures/ordinary-speech.txt")
            .lines()
            .collect();
        assert_eq!(lines.len(), 200);
        for text in lines {
            assert_eq!(explicit_trigger(text, true, 0, None), None, "{text}");
        }
    }
    #[test]
    fn not_for_keeps_pending_and_argmax_has_no_extra_threshold() {
        let mut c = Conversation::default();
        c.append("User", "unfinished", true);
        // Send at 0.34 against 29 options sharing the rest: the argmax sends, with no extra threshold.
        let keys: Vec<String> = crate::send_v3::question_v5()["criteria"].as_object().unwrap().keys().cloned().collect();
        let rest = 0.66 / (keys.len() - 1) as f64;
        let probabilities: serde_json::Map<String, Value> = keys.iter().map(|k| (k.clone(), json!(if k == "send" { 0.34 } else { rest }))).collect();
        let value = json!({"usage":{"input_tokens":100,"output_tokens":0},"answers":{"dispatch":{"choice":"send","probabilities":probabilities}}});
        assert_eq!(crate::send_v3::parse_v5(value).unwrap().choice, Choice::Send);
        assert!(c.pending_text().contains("unfinished"));
        let first = c.snapshot();
        c.append("User", "newer", true);
        c.sent(first.through);
        assert_eq!(c.pending_text(), "User: newer");
    }
}

/// Night review 20→21 Oct (listen part): "send it" in sentences (D4) and triggers during calls (D3), on Toby's own
/// lines from the archive (12–20 Oct) plus a few short variants.
#[cfg(test)]
mod night2_listen_tests {
    use super::*;
    #[test]
    fn send_it_is_a_command_only_as_its_own_short_clause() {
        for text in ["Okay, send it now.", "Send it.", "send it", "Yeah send it please", "Just send it already!", "Okay. Send it, then.", "Go ahead and send it now.", "send it with the current branch",
            // 20 Oct 18:14:14, to Foster on the call: a command in form (the call rule, not the words, keeps it out).
            "Yo, send it, send me, send me."] {
            assert_eq!(explicit_trigger(text, true, 0, None), Some(Trigger::SendIt), "{text}");
        }
        for text in [
            "prompt to the AR, you know, to the agent. Because right now, as you know I know, The decider decides whether we should send it or not send it.",
            "for the decider and he will just decide whether to actually send it or not. And then we should be providing like a context",
            "Like how much context can we give the decider to decide whether he should send it or not?",
            "And in the cases where a decider decides, okay, we have not yet, send it is not finished, then he shouldn't send it, and then next time",
            "y mucking again and at some point the step decides that okay that's time to send it and then we get the Heimdall's like answer",
            "like we can just decide that okay yeah that's send it that was like a direct question that's sent it you know",
            "ke oh let's see oh how about that like in general I think that that's the correct behavior but at the same time when we send it like I need to make sure",
            "Like yes, and exactly, like like ever everything that we transcript, like we want to send it to the LLM at some point, you know",
            "and if there is like a keyword then I can just take this and then like the last hundred characters send it to the decision model to decide whether it was a fluke or not.",
            "Uh, especially when we uh like when I take a screenshot for him to decide whether to send it or not? I think we do, right?",
            "resend it later",
        ] {
            assert_ne!(explicit_trigger(text, true, 0, None), Some(Trigger::SendIt), "{text}");
        }
    }
    #[test]
    fn the_name_as_an_address_and_as_a_mention() {
        for text in [
            "Yo, Heimdall, look at this. Uh I want you to spawn a thread",
            "Yo Heimdall, can you hear me? Can you do this thread on Ornit?",
            "Hey, hi Heimdall.",
            "9 billion. Yeah, I mean 9 billion are suck anyway. So yeah, I wouldn't even look at this. Yeah, Heimdal, we are not doing this. Complete com",
            "Oh, Heimdall animation is bugged. I can still see it.",
            "Yo, Heimdall. I am going to cook, as you probably heard.",
            "Yo, Heimdal, can you say something to me?",
            "Can you do this, Heimdall?",
            "Hi Mdal, I'm not speculating. Take a screenshot.",
        ] {
            assert!(addressed_by_name(text), "{text}");
            assert!(!call_trigger_waits(Trigger::Name, text), "{text}");
        }
        for text in [
            "Oh my god. Oh my god dude. I so I'm running like like remember Heimdall? Like the the thing I was doing? So it passively like I am sending all of the",
            "I told Foster about Heimdall yesterday",
            "the Heimdall project is huge",
        ] {
            assert!(!addressed_by_name(text), "{text}");
            assert!(call_trigger_waits(Trigger::Name, text), "{text}");
        }
    }
    /// Bug 2026-11-05T02-32-17. In the call with Angel (00:13:07) Toby's "Yeah, Heimdall is searching already." woke the
    /// agent at once as an address, though d1 said not_for_heimdall 0.99; it is a statement about Heimdall, so in a call
    /// it now waits for d1. At 02:31:58 "…call you Heimdall like so often" was already a mention (d1 decided it).
    #[test]
    fn the_name_as_the_subject_of_a_statement_is_a_mention() {
        for text in [
            "Yeah, Heimdall is searching already. Literally had a suggestion card.",
            "And by the way, in the calls, I feel like I shouldn't have to call you Heimdall like so often, you know",
            "Heimdall was down all night.",
            "Oh, Heimdall already did it.",
            "So Heimdall has the file somewhere.",
            "Heimdall doesn't hear Discord.",
        ] {
            assert!(!addressed_by_name(text), "{text}");
            assert!(call_trigger_waits(Trigger::Name, text), "{text}");
        }
        for text in [
            "Heimdall, is it done?",
            "Heimdall is it done?",
            "Heimdall did you see that",
            "Heimdall does it work now?",
            "Heimdall can you check the logs",
            "Heimdall. Is the build done?",
            "Is the build done, Heimdall?",
            "Oh, Heimdall animation is bugged. I can still see it.",
        ] {
            assert!(addressed_by_name(text), "{text}");
        }
    }
    #[test]
    fn during_a_call_a_strong_not_for_heimdall_holds_back_follow_ups_send_it_and_mentions() {
        // (text, trigger, d1 not_for_heimdall, wakes) — the 20 Oct Discord call, 18:14–19:04.
        let cases: &[(&str, Trigger, f32, bool)] = &[
            ("It's more.", Trigger::FollowUp, 0.59, false),
            ("Oh yeah. Oh yeah, like like we when even talking with Kanan, there is like 2,000 jobs for for interns", Trigger::FollowUp, 0.70, false),
            ("Yo, send it, send me, send me.", Trigger::SendIt, 0.70, false),
            ("Oh my god dude. I so I'm running like like remember Heimdall? Like the the thing I was doing?", Trigger::Name, 0.76, false),
            // Kept: below the bar, or Toby addressing Heimdall.
            ("I feel like Tony Stark right now.", Trigger::FollowUp, 0.42, true),
            ("Do it. Okay.", Trigger::FollowUp, 0.28, true),
            ("So yeah, I wouldn't even look at this. Yeah, Heimdal, we are not doing this.", Trigger::Name, 0.77, true),
            ("Oh, Heimdall animation is bugged. I can still see it.", Trigger::Name, 0.63, true),
        ];
        for (text, trigger, not_for, wakes) in cases {
            // The follow-up window is gone (decision 33): those lines fire no trigger at all now.
            assert_eq!(explicit_trigger(text, true, 1, Some(0)).is_some(), *trigger != Trigger::FollowUp, "{text}");
            let woke = !call_trigger_waits(*trigger, text) || call_trigger_holds(Some(*not_for));
            assert_eq!(woke, *wakes, "{text}");
        }
        // d1 failed: a waiting trigger wakes, as before.
        assert!(call_trigger_holds(None));
        // Typed lines and d1's own sends never wait.
        assert!(!call_trigger_waits(Trigger::Typed, "anything") && !call_trigger_waits(Trigger::D1, "anything"));
    }
}

/// Review 21 Oct (listen, item 7): requests and joined commands fire again; talk about sending stays silent.
#[cfg(test)]
mod review_1021_listen_tests {
    use super::*;
    #[test]
    fn send_it_after_a_request_frame_or_another_command_fires() {
        for text in [
            "can you send it", "Can you send it?", "let's send it", "Let's send it now.", "you can send it now",
            "You can send it now.", "Heimdall, can you send it please", "Okay so can you just send it?",
            "I want you to send it", "Yo, could you send it to Foster?", "Okay, write the reply and send it.",
            "fix the typo and then send it", "Can you check it and send it?", "Go ahead and send it now.",
        ] {
            // The name, when present, wins as the trigger; "send it" must still count.
            assert!(send_it_command(text), "{text}");
        }
        for text in [
            "so you can send it to the decider",
            "I wonder if you can send it to the decider later",
            "we can send it later",
            "when can you send it to him",
            "we write it and send it to the LLM",
            "and the decider decides whether we write it and send it or not",
            "the model reads the text and then send it is the label",
            "so we take the transcript, and you can send it to the decision model",
            // Night-2 re-review: yes/no questions, design talk and "then you can" are not commands.
            "Do you think we should check it and send it?",
            "Get the last hundred characters and send it to the decision model",
            "Make a summary and send it to the decider",
            "we take the transcript. Then you can send it to the decision model.",
        ] {
            assert!(!send_it_command(text), "{text}");
        }
    }
}

// ---- Night pass 1022: who d1's own verdict may wake (bug notes 21 Oct 15:40:05 and 00:07:17) ----

/// d1's send and not_for_heimdall this close, outside a call, on Toby's own microphone with no question card up, is
/// a send. Night pass 1022, from the archive of 20–22 Oct: of 741 Toby-mic decisions, all 12 within 0.01 were
/// addressed to Heimdall (the 00:04:51 request scored 0.47499 against 0.47497, the "Hi'm dal, hello?" wakes 0.003
/// apart); the only near-tie asides (within 0.02) were said during Discord calls, where `d1_gate` holds first.
pub const NEAR_TIE: f32 = 0.01;
/// What `d1_gate` decided about d1's own verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum D1Gate {
    /// d1's verdict stands.
    Open,
    /// A line from a call or app audio, not the user's microphone: it stays context, and never wakes the agent by itself.
    /// Written `not_toby` before 14 Nov: still read.
    #[serde(alias = "not_toby")]
    NotUser,
    /// A line held as call context whatever d1 said. Since night 1115 (Toby 14 Nov 19:03: "Whenever I'm saying
    /// something, it should receive in the same way. You shouldn't be less reactive because we are on the call.") never
    /// Toby's own: only a listened call guest's (the app decides it; d1 learned only his wakes), and older records.
    InCall,
    /// Not d1's argmax, but a near-tie of send with not_for_heimdall (`NEAR_TIE`) outside a call: a send.
    NearTie,
}
/// Night pass 1022 (bug note 21 Oct 15:40: seven wakes in a row during a Discord call on Atta's, Kanan's and Toby's
/// lines to them, all NO_REPLY, each re-reading ~80–100k cached tokens). Whether d1's own send may wake: `toby` is
/// his microphone, `no_card` no card is up at all; `answering` (his answer to Heimdall's card) is decided by
/// bridge/questions.rs. Other voices never wake by d1. Night 1115 (Toby 14 Nov 19:03): his own lines are judged the
/// same in a call as outside one; the call no longer holds them (`D1Gate::InCall` is not produced).
pub fn d1_gate(toby: bool, answering: bool, no_card: bool, probabilities: &BTreeMap<String, f32>, argmax_send: bool) -> D1Gate {
    if !toby {
        return D1Gate::NotUser;
    }
    let _ = answering;
    if argmax_send || !no_card {
        return D1Gate::Open;
    }
    let p = |k: &str| probabilities.get(k).copied().unwrap_or(0.);
    let (send, not_for, wait) = (p("send"), p("not_for_heimdall"), p("wait"));
    if send >= wait && (not_for - send).abs() < NEAR_TIE { D1Gate::NearTie } else { D1Gate::Open }
}

#[cfg(test)]
mod farewell_tests {
    use super::*;
    /// 29 Oct 22:27-22:30: his goodbye and Skyline's ended the call; the call window no longer held his lines after it.
    #[test]
    fn a_goodbye_ends_the_call_and_a_new_call_line_reopens_it() {
        assert!(farewell("Anyways, I am going to the shop now. I need to buy it. See ya, sir."));
        assert!(farewell("See ya."));
        assert!(farewell("Okay, bye!"));
        assert!(farewell("Dobra, na razie."));
        assert!(farewell("Yeah, I'll send it to you, bye."));
        for t in ["Did you see you're on the list?", "Maybe later.", "I'm going to buy it.", "Bye is a word I said earlier. And then?", "Hello.",
            "Na razie nie wiem.", "I gotta go check the logs.", "Let's talk later about the price.", "It was a good night.", "Let me see you try it."] {
            assert!(!farewell(t), "{t}");
        }
        let s = 1_000_000_000u64;
        let see_ya = 100 * s; // Skyline's "See ya." (and his own a second earlier)
        assert!(call_active(Some(see_ya), None, see_ya + 19 * s), "before: still held 19 s later");
        assert!(!call_active(Some(see_ya), Some(see_ya), see_ya + 19 * s), "22:28:12, 19 s after the goodbye");
        assert!(!call_active(Some(see_ya), Some(see_ya - 2 * s), see_ya + 91 * s), "22:29:24, after his own goodbye then theirs");
        assert!(call_active(Some(see_ya + 30 * s), Some(see_ya), see_ya + 31 * s), "someone talks in the call again");
        assert!(!call_active(Some(see_ya), None, see_ya + 121 * s), "the two minutes still end it");
        assert!(call_active(Some(see_ya - 3 * s), Some(see_ya), see_ya), "the goodbye's own line is still in the call");
    }
    /// Bug 2026-11-04T17-48-24: the goodbyes of 17:46 sat mid-line, and Toby then told Heimdall he was off the call.
    #[test]
    fn a_goodbye_mid_line_and_his_off_the_call_end_the_call() {
        assert!(farewell("Sorry, bro, take care. Good luck."), "Angel, 17:46");
        assert!(farewell("God damn. Okay man, I gotta go. I will probably come back later. I need to finish this shit because I have six hours to send the fucking CV."), "User, 17:46");
        for t in ["I'll take care of it.", "Take care of the build first, then we talk.", "Bye is a word I said earlier. And then?",
            "Nice to see you. So, about the build.", "Nie wiem na razie. Ale zobaczymy.", "Okay, see ya. Wait, one more thing about the deploy."] {
            assert!(!farewell(t), "{t}");
        }
        assert!(farewell("Okay, see ya."), "the line-end goodbyes still count at the end");
        assert!(off_call("Okay, Hamdal, you can you can talk to me now."), "17:46");
        assert!(off_call("By the way, you can talk to me right now. I am off the call."), "17:47:34");
        assert!(off_call("I left the call."));
        assert!(off_call("Dobra, możesz do mnie mówić."));
        for t in ["I'm not off the call yet.", "I'm still in the call, don't talk to me now.", "Can you call me now?", "He took off the calendar.",
            "Heimdall, what time is it?", "Dobra, możesz mówić.", "Okay, I can talk now.", "Tell me when I'm off the call.",
            "Wait till I am off the call.", "Remind me after I'm out of the call."] {
            assert!(!off_call(t), "{t}");
        }
        // Bug note 2026-11-12T17-36-58, its real lines; review of 13 Nov, non-blocker 2.
        for t in ["Okay, Hanggal, I'm back.", "I am back for sure now, Hamdow.", "Heimdall, jestem z powrotem.", "Dobra Heimdall, wróciłem."] {
            assert!(says_back(t), "{t}");
        }
        for t in ["Can you hear me? Hi Dal.", "I'm not back yet.", "Tell me when I'm back.", "Heimdall, back up the folder.",
            "Heimdall, nie jestem z powrotem.", "I'm backing it up, Heimdall."] {
            assert!(!says_back(t), "{t}");
        }
        let s = 1_000_000_000u64;
        assert!(call_active_within(Some(100 * s), None, 145 * s, 45 * s));
        assert!(!call_active_within(Some(100 * s), None, 146 * s, 45 * s));
        assert!(!call_active_within(Some(100 * s), Some(100 * s), 101 * s, 45 * s), "a goodbye still ends it");
    }
}

#[cfg(test)]
mod night_1022_gate_tests {
    use super::*;
    fn probs(send: f32, wait: f32, not_for: f32) -> BTreeMap<String, f32> {
        [("send".to_string(), send), ("wait".to_string(), wait), ("not_for_heimdall".to_string(), not_for)].into()
    }
    // Frozen Dec 17 probabilities and model choices in capture order, then label 378.
    // Replace private sentences with neutral text. The label is an owner-eligible
    // counterfactual, with no paired mic score. Each row is independent.
    #[test]
    fn dec17_frozen_followups_keep_speaker_and_model_gates() {
        let n = Names::default();
        for (text, owner, send, wait, against, chosen, expected) in [
            ("This is a reply", true, 0.1825782060623169, 0.024775249883532524, 0.7926465272903442, false, false),
            ("hi my toll", true, 0.12767457962036133, 0.022766411304473877, 0.8495590090751648, false, true),
            ("handel", false, 0.04171034321188927, 0.00901739951223135, 0.9492722749710083, false, false),
            ("haimdol", true, 0.06304343789815903, 0.009757201187312603, 0.9271993637084961, false, true),
            ("This is a reply", true, 0.07811154425144196, 0.009857051074504852, 0.9120314121246338, false, false),
            ("Hi Heimdall", true, 0.9286001324653625, 0.02176392637193203, 0.04963591694831848, true, true),
            ("This is a reply", true, 0.010476261377334595, 0.0025726365856826305, 0.9869511127471924, false, false),
            ("This is a reply", true, 0.09421878308057785, 0.015023128129541874, 0.8907580971717834, false, false),
            ("This is a reply", true, 0.12374154478311539, 0.009961954317986965, 0.8662964701652527, false, false),
            ("This is a reply", true, 0.04419998452067375, 0.008306135423481464, 0.9474939107894897, false, false),
            ("This is a reply", true, 0.016878893598914146, 0.0035687515046447515, 0.9795523285865784, false, false),
            ("haimdal", true, 0.06530660390853882, 0.005944740027189255, 0.9287486672401428, false, true),
            ("This is a reply", true, 0.01627589389681816, 0.00530161103233695, 0.9784225225448608, false, false),
        ] {
            let p = probs(send, wait, against);
            let name = final_trigger_for(&n, text, owner, owner, 2, Some(1));
            let gate = d1_gate(owner, false, true, &p, chosen);
            let wake = name.is_some() || gate == D1Gate::NearTie || (gate == D1Gate::Open && chosen);
            assert_eq!(wake, expected, "{text} {send}");
            assert_eq!(final_trigger_for(&n, text, false, true, 2, Some(1)), None);
            assert_eq!(d1_gate(false, false, true, &p, chosen), D1Gate::NotUser);
        }
    }
    /// Bug note 21 Oct 15:40: Discord speakers' lines never wake by d1, whatever it says. Night 1115 (Toby 14 Nov
    /// 19:03): his own lines in a call get d1's verdict as outside one ("Gangdal, hello.", send 0.97, was held).
    #[test]
    fn other_voices_never_wake_by_d1_and_his_lines_are_judged_the_same_in_a_call() {
        let sure_send = probs(0.9, 0.05, 0.05);
        assert_eq!(d1_gate(false, false, true, &sure_send, true), D1Gate::NotUser, "[Discord · Atta] Oh, it's insane.");
        assert_eq!(d1_gate(true, false, true, &sure_send, true), D1Gate::Open, "his line, in a call or not");
        assert_eq!(d1_gate(true, true, false, &sure_send, true), D1Gate::Open, "his spoken answer to Heimdall's card");
    }
    /// Bug note 21 Oct 00:07 (night pass 3 finding): the long direct request at 00:04:51 scored not_for_heimdall
    /// 0.47499 against send 0.47497 with the agent idle and no call: it is a send now. Only within `NEAR_TIE`, only
    /// when send is not below wait, only with no card up.
    #[test]
    fn a_near_tie_outside_a_call_sends_and_nothing_wider_does() {
        assert_eq!(d1_gate(true, false, true, &probs(0.47497, 0.05004, 0.47499), false), D1Gate::NearTie, "00:04:51");
        assert_eq!(d1_gate(true, false, true, &probs(0.471, 0.056, 0.473), false), D1Gate::NearTie, "19:20:39 Hi'm dal, hello?");
        assert_eq!(d1_gate(true, false, true, &probs(0.372, 0.249, 0.379), false), D1Gate::NearTie, "00:17:19 the wake-sound note");
        assert_eq!(d1_gate(true, false, true, &probs(0.455, 0.073, 0.472), false), D1Gate::Open, "0.017 apart: d1 stands");
        assert_eq!(d1_gate(true, false, true, &probs(0.332, 0.335, 0.333), false), D1Gate::Open, "wait leads: mid-sentence");
        assert_eq!(d1_gate(true, true, false, &probs(0.47, 0.06, 0.47), false), D1Gate::Open, "a card is up: bridge/questions.rs decides");
        assert_eq!(d1_gate(true, false, true, &probs(0.2, 0.1, 0.7), false), D1Gate::Open);
        assert_eq!(d1_gate(true, false, true, &probs(0.6, 0.1, 0.3), true), D1Gate::Open, "d1's own send");
    }
}

#[cfg(test)]
mod name_spotting_1115_tests {
    use super::*;
    fn wakes(text: &str) -> bool {
        explicit_trigger_for(&Names::default(), text, true, 0, None) == Some(Trigger::Name)
    }
    fn addressed(text: &str) -> bool {
        addressed_by_name_for(&Names::default(), text)
    }
    /// 14 Nov 19:01:17, in a Discord "call" that was only a stream: model send 0.97, held, no name trigger.
    #[test]
    fn gangdal() { assert!(wakes("Gangdal, hello.") && addressed("Gangdal, hello.")); }
    /// 12 Nov 16:59.
    #[test]
    fn hi_middle() { assert!(wakes("Hi Middle, hello?") && addressed("Hi Middle, hello?")); }
    /// 13 Nov 12:25.
    #[test]
    fn idol_as_a_trailing_vocative() {
        assert!(wakes("Do you hear me, Idol?") && addressed("Do you hear me, Idol?"));
        assert!(wakes("Idol, open the report."));
    }
    #[test]
    fn handel() { assert!(wakes("Handel, can you check the build?") && addressed("Handel, can you check the build?")); }
    #[test]
    fn hangal() { assert!(wakes("Hangal, what time is it?") && addressed("Okay, Hangal, what time is it?")); }
    #[test]
    fn amdal() { assert!(wakes("Amdal, are you there?") && addressed("Amdal, are you there?")); }
    #[test]
    fn heimdorn() { assert!(wakes("Heimdorn, stop.") && addressed("Hey Heimdorn, stop.")); }
    /// 12 Nov 17:13, at the line start, addressing: "Heimdall, check the license".
    #[test]
    fn hamilton_at_a_line_start() {
        assert!(wakes("Hamilton checked the license.") && addressed("Hamilton checked the license."));
        assert!(wakes("Hamilton, open the page."));
    }
    /// 12 Nov 13:51.
    #[test]
    fn hamdaljutara() { assert!(wakes("Hamdaljutara.") && addressed("Hamdaljutara.")); }
    /// 13 Nov 16:10: after a question mark, a new sentence.
    #[test]
    fn hamitol() {
        let t = "I want the entire thing, what are you doing? Hamitol, the entire thing.";
        assert!(wakes(t) && addressed(t));
    }
    /// A known spelling as a trailing vocative after "hello / hear me / you there", with or without a comma.
    #[test]
    fn trailing_vocative_after_a_greeting_or_check() {
        for t in ["Can you hear me Hamdal?", "Hey, you there Hamdow?", "Hello Hamitol", "Okay hello Gangdal.", "Are you there, Hangal?"] {
            assert!(wakes(t) && addressed(t), "{t}");
        }
    }
    /// Ordinary sentences with the ambiguous words, not addressed to Heimdall, do not wake it.
    #[test]
    fn ordinary_sentences_with_idol_handel_hamilton_do_not_wake() {
        for t in ["My idol is Messi.", "He is a pop idol, you know.", "I love Handel and Bach.", "We listened to Handel yesterday.",
            "Hamilton is a great musical.", "Lewis Hamilton won again.", "Hamilton finished fifth.", "Hamilton started from pole.", "Hamilton played well.", "Have you seen Hamilton?", "Idol is on tonight.",
            "Handel wrote the Messiah.", "The idol of the village, Handel.", "I went to the gang dal place."] {
            assert!(!wakes(t), "{t}");
            assert!(!addressed(t), "{t}");
        }
    }
}
