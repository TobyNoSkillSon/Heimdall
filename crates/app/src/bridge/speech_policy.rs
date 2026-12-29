//! When Heimdall makes a sound, and when it keeps quiet (night pass 3, 21 Oct).
//!
//! **Wake sound.** Toby (21 Oct, 00:17): "whenever the decider decides to send a message to the agent, there should
//! be a little ring noise, some sound to indicate that the message was actually sent." A spoken wake (his name, "send
//! it", the follow-up window or d1's send; `Pipeline::dispatch_pending`) plays macOS's own Tink, quietly, and so does
//! a typed message (bridge/typed_arrival.rs, 30 Oct); the Agent-off dry run does not. Settings `wake_sound`, the menu's Speaking ▸ Wake Sound, on by default.
//! The cue is Heimdall's own sound on the microphone, kept out the way its voice is: from the moment Tink starts on
//! the main queue (the play request until then) to `CUE_WINDOW` later it counts as Heimdall audible, so speech
//! starting then is not Toby's turn (`hold`), and a microphone utterance lying wholly inside that window is archived
//! only, never a transcript turn, a decision or a wake (pipeline/utterances.rs).
//!
//! **Calls hold nothing** (night 1127, bug notes 2026-11-27T13-08-25, 13-10-31, 13-10-42, 13-11-43). From 12:36 to
//! 13:05 on 27 Nov Toby was on a Discord call; Heimdall's notices and replies were held for the call and landed as a
//! burst afterwards ("what's the newest?"). Toby, 13:10: "maybe you can just talk to me always, even when I'm on a
//! call… and I can just click 'shut up'… probably that would be the safest… no checks"; 13:11: keep exactly today's
//! behaviour toward his own voice, and other people's voices must not hold or queue Heimdall's speech. So every line is
//! said at once on a call, exactly as off it, whatever run it belongs to: nothing waits for a gap in the others' talk
//! (the 5 Nov `PATIENCE`), nothing is held for after the call (the 20 Oct–14 Nov call hold and its replay), and nothing
//! is replayed when the call ends.
//! **Only listened guests interrupt** (night 1130, bug note 2026-11-29T08-17-16; Toby, 29 Nov 08:17: "a voice of someone
//! who I'm supposed to listen to… Anything else doesn't interrupt you and doesn't stop you", narrowing night 1128's "the
//! guests should absolutely be able to interrupt you"): a voice opening on a call source is reported to the app
//! (`set_call_voice_hook`). With nobody listened to it stops nothing; while Toby listens to a guest (`listen_to`) a voice
//! still open `GUEST_CUT_AFTER` later stops Heimdall only when the speaker tracker attributes it to a listened guest
//! (bridge/call_interrupt.rs). A cut stops what plays and
//! drops what is queued; nothing of it waits or replays later (the night 1127 rule stands). Only Toby's own microphone turns a line into text (`hold`), in a call or not. The words
//! show on the island as each sentence plays; the island's Stop is his "shut up", and it drops what is queued, held
//! for his silence or waiting for a retry (`Tools::stop_pressed`).
//!
//! The call is still detected (`in_conversation`, below): while Toby is in a call Heimdall speaks quieter
//! (`CALL_VOICE_GAIN`, bug note 2026-11-05T00-10-37: "you're loud"), and the decider and the suggester read it.
//!
//! **In a conversation.** Toby is in a conversation while the call shows it is live: a call app's
//! line with words (Discord, Zoom, Slack, Teams, FaceTime: `context_policy::CALL_BUNDLES`, diarized or still waiting
//! for its speaker) ended at most `CONVERSATION_NS` (45 s) ago, or another participant is talking on a call source now
//! (its voice is open, `other_voice`). It ends at once with a goodbye in the call or Toby's "I'm off the call" / "you
//! can talk to me now" (`decide::send::{farewell, off_call}`), or his address by name while nobody else on the call
//! speaks (`nobody_else_since`; bug note 2026-11-12T17-36-58), and `CALL_SOURCE_GONE` after the last call source
//! stops playing (a stalled tap, App Audio switched off or sleep leave only the window). Only a live conversation is a
//! call (`call_line`): a named person's line, or one around his own talk to others; a stream or video in a call app is
//! not.
//!
//! **Held lines** are now only Toby's own: a notice run's line he talked over, held for his silence (quiet hold, lane
//! S), and a line held for the arrival settle. Each is said once he is quiet, within `HELD_FOR` (a minute; bug note
//! 2026-11-05T02-32-37: "I don't really want a voice line after five minutes; what's the point?"), at most `HELD_LINES`
//! wait, and Stop drops them all (`drop_held`). One log line per replay and per drop.
//!
//! `ask` cards are never read aloud ("the text to speech by default reads those typed questions, which
//! is kind of annoying"); they show silently in every mode (mcp_actions.rs).
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
#[cfg(test)]
use super::speech_gate::cue_allowed;

// ---- Mac reply speech routing (remote/speech_route.rs) ----
thread_local! {
    /// The line `mcp_actions::Host::say_as` is about to queue on this thread is a phone turn's line said on the Mac's
    /// AirPods: pinned to that output device while the condition holds (`speak::SpeechQueue::speak_pinned`), so its
    /// stream opens on that device itself and never moves to the speakers. Taken first thing by `Tools::speak`, so a
    /// call that queues nothing never passes it to a later line.
    pub(crate) static NEXT_PIN: std::cell::RefCell<Option<(u32, Arc<AtomicBool>)>> = const { std::cell::RefCell::new(None) };
}
// ---- end Mac reply speech routing ----

/// The held-reply cue (`SpeechPolicy::held_cue`): macOS's Pop, unlike the wake's Tink, at the same quarter volume.
#[cfg_attr(test, allow(dead_code))]
pub(crate) const HELD_CUE_SOUND: &str = "Pop";
/// At most one held-reply cue this often: a held reply's several lines make one sound.
pub(crate) const HELD_CUE_EVERY: Duration = Duration::from_secs(15);
/// How long Pop sounds (about 0.2 s, with output latency).
pub(crate) const HELD_CUE_SOUNDING: Duration = Duration::from_millis(400);
/// The cue: macOS's Tink, a soft 0.56-second tick, at a quarter of the output volume.
#[cfg_attr(test, allow(dead_code))]
pub(crate) const CUE_SOUND: &str = "Tink";
/// Loki's private mode (loki/): the system sounds of the switch, one each way, unlike every other cue.
#[cfg_attr(test, allow(dead_code))]
pub(crate) const LOKI_ON_SOUND: &str = "Bottle";
#[cfg_attr(test, allow(dead_code))]
pub(crate) const LOKI_OFF_SOUND: &str = "Purr";
#[cfg_attr(test, allow(dead_code))]
pub(crate) const CUE_VOLUME: f32 = 0.25;
/// The cue counts as Heimdall's own sound from its start for this long: Tink's 0.56 s, the output and
/// microphone latency (tens of ms), and the room's tail.
pub(crate) const CUE_WINDOW: Duration = Duration::from_millis(1_000);
/// A conversation lasts while a call line ended this recently: past every in-call trigger of 20 Oct (0-36 s after a
/// call line), well short of the decider's two minutes, which kept Heimdall quiet after the call (bug
/// 2026-11-04T17-48-24).
pub(crate) const CONVERSATION_NS: u64 = 45_000_000_000;
/// A call line is a live conversation when Toby talked to someone other than Heimdall this close to it (`call_line`):
/// the decider's former call window (20 Oct: every in-call trigger came 0–36 s after a call line).
pub(crate) const LIVE_EXCHANGE_NS: u64 = 120_000_000_000;
/// The last call source stopped this long ago: the call is over. A route change brings a source back within about 100 ms
/// (17:41:16-17:41:17, 33 and 70 ms), so it never ends a call.
pub(crate) const CALL_SOURCE_GONE: Duration = Duration::from_secs(3);
/// A call source's voice open longer than this without its end proves nothing more (a detector that missed the end).
pub(crate) const OPEN_VOICE_MAX: Duration = Duration::from_secs(60);
/// Heimdall's voice level while Toby is in a call (bug note 2026-11-05T00-10-37, Toby 00:10: "you're loud"): half the
/// amplitude, about 6 dB down, under the call's voices instead of over them.
pub(crate) const CALL_VOICE_GAIN: f32 = 0.5;
/// A guest's voice on a call source must last this long while Heimdall is audible before it stops him: past a click,
/// a cough or a blip of echo (bug note 2026-11-05T02-32-17; restored night 1128).
pub(crate) const GUEST_CUT_AFTER: Duration = Duration::from_millis(400);
/// What the app does when a voice opens (`Some(start)`) or ends (`None`) on call source `source` (`set_call_voice_hook`).
pub(crate) type CallVoiceHook = Arc<dyn Fn(&str, Option<u64>) + Send + Sync>;

/// Toby's `words` ask Heimdall to listen to `target`: a "listen" or "słuchaj" not negated just before it ("stop
/// listening", "don't listen", "nie słuchaj"), followed within a few words by the target's name ("listen to Vim and
/// angel sister"), or at once by him, her or them ("listen to him", "posłuchaj go"). A "not" or "but" ends the list
/// ("listen to Vim, not Kuba").
pub(crate) fn asks_to_listen(words: &str, target: &str) -> bool { listen_ask(words, target, &[]) == ListenAsk::Yes }

// ---- night1203 persona-listen ----
/// Bug note 2026-12-02T14-16-47: Toby said "listen to Fosta" for the speaker "Foster" and "Listen to Kanon" for
/// "Kanan", and both were refused, so he had to say it again ("stop with this safety shit… don't ask me anymore"). A
/// spoken name now counts as the speaker label it sounds like when it is clearly the closest of the call's speakers;
/// when two speakers are about as close, Heimdall asks him which one.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ListenAsk {
    No,
    Yes,
    /// His words named someone who sounds like more than one of the call's speakers: these, closest first.
    Unclear(Vec<String>),
}

/// The least similarity (0 to 1) for a spoken name to stand for a speaker label it does not spell.
const NAME_SIMILAR: f32 = 0.75;
/// How much closer the best speaker must be than the next one for the spoken name to be his.
const NAME_MARGIN: f32 = 0.15;

fn levenshtein(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut diag = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let up = row[j + 1];
            row[j + 1] = (up + 1).min(row[j] + 1).min(diag + usize::from(ca != cb));
            diag = up;
        }
    }
    row[b.len()]
}

fn similar(a: &str, b: &str) -> f32 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let longest = a.len().max(b.len());
    if longest == 0 { return 0.0 }
    1.0 - levenshtein(&a, &b) as f32 / longest as f32
}

/// A name as it sounds: Polish letters plain, a final "er"/"re" as the "a" a non-rhotic speaker or a transcript
/// gives it ("Foster", "Fosta"), sound-alike consonants together, every vowel one sound, no doubled letters.
pub(crate) fn sound_key(name: &str) -> String {
    let plain: String = name.to_lowercase().chars().filter_map(|c| Some(match c {
        'ą' => 'a', 'ć' => 'c', 'ę' => 'e', 'ł' => 'l', 'ń' => 'n', 'ó' => 'o', 'ś' | 'ź' | 'ż' => 's',
        c if c.is_alphanumeric() => c,
        _ => return None,
    })).collect();
    let plain = plain.replace("ph", "f").replace("ck", "k").replace("th", "t").replace("sch", "s").replace("sz", "s").replace("cz", "c");
    let plain = match plain.strip_suffix("er").or_else(|| plain.strip_suffix("re")).or_else(|| plain.strip_suffix("ah")) {
        Some(stem) if stem.chars().count() >= 2 => format!("{stem}a"),
        _ => plain,
    };
    let mut key = String::new();
    for c in plain.chars() {
        let c = match c { 'a' | 'e' | 'i' | 'o' | 'u' | 'y' => 'a', 'c' | 'k' | 'q' | 'g' => 'k', 'z' => 's', 'w' => 'v', 'd' => 't', 'b' => 'p', c => c };
        if !key.ends_with(c) { key.push(c) }
    }
    key
}

/// How close the spoken words are to a name, 0 to 1: the spelling's similarity, or the sound's when it is closer
/// (the same sound counts as 0.9, never as an exact spelling).
fn name_closeness(spoken: &str, name: &str) -> f32 {
    let (spoken, name) = (spoken.to_lowercase(), name.to_lowercase());
    if spoken == name { return 1.0 }
    let (ks, kn) = (sound_key(&spoken), sound_key(&name));
    let sound = if ks == kn { 0.9 } else { similar(&ks, &kn) * 0.9 };
    similar(&spoken, &name).max(sound)
}

/// Words that never stand for a misheard name (review 1203 #5): fillers around "listen to …", in English and Polish.
const FILLERS: &[&str] = &[
    "the", "and", "for", "one", "can", "that", "this", "these", "those", "you", "your", "yours", "her", "him", "his", "them", "they", "she",
    "now", "right", "just", "please", "then", "again", "also", "too", "only", "with", "what", "who", "while", "here", "there", "all",
    "second", "seconds", "sec", "minute", "minutes", "moment", "bit", "little", "more", "some", "say", "says", "said", "hear", "talk",
    "okay", "yes", "not", "but", "out", "let", "lets", "get", "got", "are", "was", "will", "would", "could", "should", "has", "have",
    "teraz", "tylko", "proszę", "prosze", "chwilę", "chwile", "sekundę", "sekunde", "jeszcze", "też", "tez", "tego", "tej", "ten", "tam",
    "tutaj", "jak", "czy", "ale", "albo", "się", "sie", "mnie", "nas", "jego", "ich", "nich",
];
/// After an exact name, these keep a list of names going ("listen to Vim and Fosta").
const LIST_GOES_ON: &[&str] = &["and", "plus", "also", "i", "oraz"];
fn filler(word: &str) -> bool { word.chars().count() < 3 || FILLERS.contains(&word) }
fn name_tokens(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).map(str::to_lowercase).collect()
}

/// Whose a spoken name is, from its closeness to the target (`mine`, at least `NAME_SIMILAR`) and to the call's other
/// speakers.
#[derive(Clone, Debug, PartialEq)]
enum Settle {
    /// The target's: no other speaker within `NAME_MARGIN` of it.
    Mine,
    /// Another speaker's: at least `NAME_MARGIN` closer than the target.
    Theirs,
    /// A near tie: the target and the speakers within `NAME_MARGIN`, closest first.
    Ask(Vec<String>),
}
/// Review 1203 #5: a rival counts by the margin alone. The first version left out rivals under `NAME_SIMILAR`, so a
/// 0.75 match against a 0.72 one took the 0.75 without asking.
fn settle(target: &str, mine: f32, rivals: &[(f32, &str)]) -> Settle {
    if rivals.iter().any(|(c, _)| *c >= mine + NAME_MARGIN) { return Settle::Theirs }
    let mut close: Vec<(f32, &str)> = rivals.iter().copied().filter(|(c, _)| *c > mine - NAME_MARGIN).collect();
    if close.is_empty() { return Settle::Mine }
    close.push((mine, target));
    close.sort_by(|a, b| b.0.total_cmp(&a.0));
    Settle::Ask(close.into_iter().map(|(_, n)| n.to_owned()).collect())
}

/// Toby's `words` ask Heimdall to listen to `target`, with the spoken name matched against `speakers` (the call's
/// current speaker labels; `target` is always one of them): `asks_to_listen`'s rule, and a name he said that is not
/// `target`'s spelling counts when it sounds like `target` and clearly like no other speaker there. With no speakers
/// known, only the exact name counts.
pub(crate) fn listen_ask(words: &str, target: &str, speakers: &[String]) -> ListenAsk {
// ---- end night1203 persona-listen ----
    const NOT: &[&str] = &["stop", "don", "dont", "t", "not", "never", "quit", "no", "nie"];
    const PRONOUNS: &[&str] = &["him", "her", "them", "jego", "go", "ją", "nią", "nia", "ich", "nich"];
    const ENDS: &[&str] = &["not", "nie", "but", "ale", "except", "oprócz"];
    const POINTERS: &[&str] = &["this", "that", "tego", "tej", "tę", "te"];
    const PEOPLE: &[&str] = &["guy", "man", "woman", "lady", "girl", "boy", "person", "dude", "gentleman", "pana", "pani", "gościa", "goscia", "faceta", "chłopaka", "chlopaka", "dziewczyny", "osoby", "kobiety"];
    let tokens: Vec<String> = words.split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).map(str::to_lowercase).collect();
    let name: Vec<String> = target.split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).map(str::to_lowercase).collect();
    let listen = |t: &str| t.starts_with("listen") || ["słuchaj", "sluchaj", "posłuchaj", "posluchaj", "słuchać", "sluchac"].iter().any(|k| t.starts_with(k));
    // ---- night1203 persona-listen ---- the other speakers a spoken name could be (never the target twice).
    let others: Vec<&str> = speakers.iter().map(String::as_str).filter(|s| !s.trim().eq_ignore_ascii_case(target.trim())).collect();
    let mut unclear: Option<Vec<String>> = None;
    for (i, t) in tokens.iter().enumerate() {
        if !listen(t) || tokens[i.saturating_sub(2)..i].iter().any(|p| NOT.contains(&p.as_str())) {
            continue;
        }
        let after: Vec<&str> = tokens[i + 1..].iter().map(String::as_str).take_while(|w| !ENDS.contains(w)).take(8).collect();
        let first = after.iter().copied().find(|w| !matches!(*w, "to" | "also" | "too" | "do"));
        let named = !name.is_empty() && after.windows(name.len()).any(|w| w.iter().zip(&name).all(|(a, b)| *a == b.as_str()));
        // "Listen to this guy" (Toby, 28 Nov: a person in the room, pipeline/room_voice.rs): a pointer and a person.
        let pointed = first.is_some_and(|w| POINTERS.contains(&w))
            && after.iter().skip_while(|w| !POINTERS.contains(w)).nth(1).is_some_and(|w| PEOPLE.contains(w));
        if named || pointed || first.is_some_and(|w| PRONOUNS.contains(&w)) {
            return ListenAsk::Yes;
        }
        // ---- night1203 persona-listen ---- a misheard name: the spoken words as long as the target's name, each
        // window of them, in the order he said them. Review 1203 #5: filler words ("one", "can", "the", "that") and
        // words under three letters never stand for a name, and an exact name of another speaker ends the search there
        // ("listen to Foster for one second" is Foster's, never a guest's whom "one" sounds like), unless a list goes
        // on after it ("listen to Vim and Fosta").
        // No call speakers known: only the exact name counts, since nothing says no one else sounds like it.
        if name.is_empty() || speakers.is_empty() { continue }
        let exact: Vec<Vec<String>> = others.iter().map(|o| name_tokens(o)).filter(|n| !n.is_empty()).collect();
        let mut p = 0;
        while p < after.len() {
            let theirs = exact.iter().filter(|n| after[p..].len() >= n.len() && after[p..p + n.len()].iter().zip(n.iter()).all(|(a, b)| *a == b.as_str())).map(Vec::len).max();
            if let Some(len) = theirs {
                p += len;
                if after.get(p).is_some_and(|w| LIST_GOES_ON.contains(w)) { p += 1; continue }
                break;
            }
            let Some(w) = after.get(p..p + name.len()) else { break };
            p += 1;
            if w.iter().any(|t| filler(t)) { continue }
            let spoken = w.join(" ");
            let mine = name_closeness(&spoken, target);
            if mine < NAME_SIMILAR { continue }
            let rivals: Vec<(f32, &str)> = others.iter().map(|o| (name_closeness(&spoken, o), *o)).collect();
            match settle(target.trim(), mine, &rivals) {
                Settle::Mine => return ListenAsk::Yes,
                Settle::Theirs => continue,
                Settle::Ask(names) => { unclear.get_or_insert(names); }
            }
        }
    }
    unclear.map_or(ListenAsk::No, ListenAsk::Unclear)
}

/// Plays the cue. Production: Tink through AppKit on the main queue; tests count instead and never play.
pub(crate) type CuePlayer = Arc<dyn Fn() + Send + Sync>;

pub(crate) struct SpeechPolicy {
    // ---- night1130 speech-gate ---- the wake sound's plays and skips and held lines' drops are journalled there.
    journal: Option<Arc<super::speech_gate::Journal>>,
    /// Settings `wake_sound`.
    cue_on: AtomicBool,
    /// Settings `speak_replies` (`cue_allowed`).
    speaking_on: AtomicBool,
    /// Tests: the default output is Bluetooth.
    #[cfg(test)]
    test_bluetooth: AtomicBool,
    /// Tests (fresh review S4, night 1114): settles that arrive while this is set wait for `test_release_settle`, so a
    /// test reads the run's state before the dry-run agent ends it. (held, a settle arrived meanwhile)
    #[cfg(test)]
    test_settle_hold: Mutex<(bool, bool)>,
    /// Tests: the mode switch cues played (`mode_cue`), true for Loki on air.
    #[cfg(test)]
    pub(crate) test_mode_cues: Mutex<Vec<bool>>,
    /// Host clock of the last cue's start (0: none): its play request, then the moment it actually started playing
    /// (the main queue may run it later; `cue_started`).
    cue_at_ns: Arc<AtomicU64>,
    player: Mutex<CuePlayer>,
    /// The held-reply cue (`held_cue`, night 1115): its player and when it last played (host clock; 0: never).
    held_player: Mutex<CuePlayer>,
    held_cue_ns: AtomicU64,
    /// The latest call line that showed no live conversation (`call_line`; 0: none), and when Toby last talked to
    /// someone other than Heimdall (`toby_talked_to_others`; 0: never).
    unlive_line_ns: AtomicU64,
    toby_others_ns: AtomicU64,
    /// Host clock of the latest end of a call line with words (0: none).
    other_line_ns: AtomicU64,
    /// When Toby's own last line to the call ended (host clock; 0: none): his address by name ends a call only after
    /// the others and he have both been quiet `ADDRESS_GAP_NS` (review of the night pass, 13 Nov, non-blocker 2).
    toby_call_line_ns: AtomicU64,
    /// Call sources whose voice is open now (another participant talking), with the host clock it started.
    other_voice: Mutex<std::collections::HashMap<String, u64>>,
    /// Host clock the last call source stopped (0: one is open, or none stopped).
    call_gone_ns: AtomicU64,
    /// A goodbye in the call (or Toby's "I'm off the call") ended then: the conversation is over
    /// (`decide::send::call_active_within`).
    farewell_ns: AtomicU64,
    /// The agent's current run was woken by Toby addressing Heimdall by name: its replies may be spoken during a
    /// conversation. Cleared when the run settles, Toby stops it, or the agent starts. Shared with the skipped reply's
    /// retry, which sets it as it wakes the agent (`addressed_flag`).
    addressed: Arc<AtomicBool>,
    /// The app's reaction to a voice on a call source (`set_call_voice_hook`; none in unit tests).
    call_voice_hook: Mutex<Option<CallVoiceHook>>,
    /// At least one guest is listened to (`listen_to`): only the listened guests' and unlabelled voices on the call
    /// may stop Heimdall (bridge/call_interrupt.rs). Set by the pipeline whenever the listened set changes.
    listening_guests: AtomicBool,
    /// The speaker tracker's latest verdict on the voice open on each call source, with the voice's start (host clock)
    /// it is about (`voice_attributed`).
    voice_who: Mutex<std::collections::HashMap<String, (u64, super::call_interrupt::CallVoiceWho)>>,
    /// Host-clock spans of Heimdall's own short sounds besides the cue (instant acknowledgements, pipeline/ack.rs),
    /// newest last, at most `OWN_SOUNDS`.
    /// Each is (opens, sounds until, closes): see `own_sound_until`.
    own: Mutex<std::collections::VecDeque<(u64, u64, u64)>>,
    /// Sentences Heimdall played through speakers, newest last, at most `PLAYED`: the echo guard's reference
    /// (pipeline/echo_guard.rs). The last one stays open (`u64::MAX`) until the next starts or the voice stops.
    played: Mutex<std::collections::VecDeque<Played>>,
    /// Host clock until which Apple's echo cancellation is wanted (0: never): every played sentence keeps it on for
    /// `ECHO_CANCEL_TAIL` after the voice stops (bridge/echo_cancel.rs). Never ahead of a wake: the unit ducks and
    /// looks like a call, so it waits for a reply that will really be spoken (review 23 Oct).
    echo_cancel_until: AtomicU64,
    /// Settings `echo_cancel_off`.
    echo_cancel_off: AtomicBool,
    /// Who woke the agent's current run, for `listen_to` (pipeline/listen_to.rs): Toby's own words with their host
    /// time, and whether a guest's line woke or steered it. Cleared when the run settles.
    run_voices: Mutex<RunVoices>,
    word_fixes: Mutex<crate::word_fixes::Fixes>,
    /// Lines held in a conversation, oldest first, at most `HELD_LINES`: said once it is over (`due_held`).
    held: Mutex<std::collections::VecDeque<HeldLine>>,
    // The policy owns one reference. Each mic turn keeps a clone through final,
    // decision and wake admission. Abandoned work releases its claim on drop.
    mic_decisions: std::sync::Arc<()>,

    /// Host clock of the latest reply queued for speech (0: none). Lines held before it are superseded.
    reply_queued_ns: AtomicU64,
    /// Host clock of Toby's latest words that reached the agent (0: none). Lines held before them are superseded.
    toby_words_ns: AtomicU64,
    // ---- quiet hold (lane S, night 1113): a notice's reply waits for Toby's silence ----
    /// Speech jobs of runs no words of Toby's woke (a task result, a notice, a scheduled wake), with what holding
    /// them needs: skipped while he talks, they are held for his silence instead (`hold_quiet`).
    notice_jobs: Mutex<std::collections::HashMap<u64, NoticeJob>>,
    /// Quiet-held lines dropped unsaid (stale), to tell the agent once (`take_unsaid`).
    unsaid: Mutex<Vec<String>>,
    // ---- end quiet hold ----
    // ---- arrival settle (night 1116): news waits a moment after he gets home ----
    /// Host clock of the latest arrival-home notice (0: none since start; `arrived`).
    arrived_ns: AtomicU64,
    /// Host clock of the end of Toby's latest own speech on a microphone (0: none; `toby_spoke`).
    toby_spoke_ns: AtomicU64,
    /// Arrival-held lines that went stale before they were ever shown: shown now (`take_unshown`).
    unshown: Mutex<Vec<String>>,
    // ---- end arrival settle ----
    /// Bug note 2026-12-15T02-53-07: held lines that answer a task result (`Provenance::answers`) and will never be said,
    /// with how that ends them, for `Tools::settle_answer_lines` (`take_answer_ends`).
    answer_ends: Mutex<Vec<(String, super::speech_gate::Reach, String)>>,
}
/// A reply held because Toby was in a conversation, kept to be said once it is over.
#[derive(Clone)]
pub(crate) struct HeldLine {
    pub(crate) text: String,
    pub(crate) language: String,
    /// Host clock when it was held.
    pub(crate) held_ns: u64,
    /// The delivery epoch it was said in: Agent Off or Heimdall Off since then means it is never said (review 4 Nov).
    pub(crate) permit: agent::delivery::DeliveryPermit,
    /// The phone turn it was held in (the phone's id), said under it when released (`remote::with_speech_turn`).
    pub(crate) turn: Option<String>,
    /// Held because Toby was talking when a notice's reply would have played, not because of a conversation
    /// (`hold_quiet`): said once he is quiet, never superseded by a newer reply, taken into his wake's note.
    pub(crate) quiet: bool,
    /// Held after an arrival home (`hold_arrival`): not due before this host clock unless Toby speaks first (0: due
    /// now). Its `HELD_FOR` counts from when it became due, not from when it was held.
    pub(crate) not_before: u64,
    /// Held after an arrival home and never shown on the island: shown if it goes stale unsaid.
    pub(crate) arrival: bool,
    /// ---- dup1214 ---- what it voices, said under it when released (`Provenance::scope`). Empty: a line of its own.
    pub(crate) provenance: Provenance,
}
/// A held line `due_held` gives back to say now. `addressed`: Toby's words reached the agent after it was held, so it is
/// said even in a conversation.
pub(crate) struct Due {
    pub(crate) line: HeldLine,
    pub(crate) addressed: bool,
}
/// Held lines kept for after the conversation; the oldest goes first past it.
pub(crate) const HELD_LINES: usize = 4;
/// A held line older than this is never said, in the call or after it: it stays as the text shown when it was held.
/// Toby, 5 Nov 02:32 (bug note 2026-11-05T02-32-37): speak it "within about 30-60 s; otherwise leave it as text only".
/// Was 600 s: held lines were said 136-472 s late (20:51:34 178 s, 00:21:01 372 s, bug note 2026-11-05T00-14-40).
pub(crate) const HELD_FOR: Duration = Duration::from_secs(60);
// ---- quiet hold (lane S, night 1113): a notice's reply waits for Toby's silence ----
// Toby, 12 Nov 06:55 ("Yeah" to Heimdall's proposal): a task result or notice that would play while he is talking was
// skipped and shown as text only ("This was not said"); about a dozen of 46 dropped replies on 10-11 Nov were such
// notices. Now a line of a run no words of his woke is held instead (`hold_quiet`) and said once he has been quiet for
// `hold::QUIET_AFTER`, through `due_held` and `mcp_actions::Host::replay_held` like a line held in a call: never on a
// call or with Speaking, Heimdall or the agent off, at most `HELD_LINES` waiting, and never later than `HELD_FOR` (a
// minute) after it was first due, after which it stays as the text shown at once and the agent is told
// (`quiet_dropped_note`). If his words reach the agent first, the held lines join that wake's note and one answer covers
// both. A reply to his own words that he talked over is still skipped and answered fresh, as before.
/// A notice run's speech job, as `hold_quiet` needs it.
pub(crate) struct NoticeJob {
    pub(crate) language: String,
    pub(crate) permit: agent::delivery::DeliveryPermit,
    /// A replayed quiet-held line: when it was first held (its `HELD_FOR` counts from then).
    pub(crate) first_held: Option<u64>,
    /// ---- dup1214 ---- what the line voices (`Provenance`), read as it was queued: kept if it is held for quiet.
    pub(crate) provenance: Provenance,
}
// ---- dup1214 held provenance ----
// Bug note 2026-12-14T17-34-11, follow-up: a line said at once names what it voices (the relay's messages, `data.origin`;
// a `speak` call, `data.call`; `heimdall_journal::hook`), so the chat keeps one row for it. A line held (the arrival
// settle, Toby's silence, Loki's private mode) and said later lost that identity: its spoken record was a fresh line
// of its own, a second bubble of the same message. The held line now keeps its provenance and is said under it. A line
// held with none (an app line, an older record) is said with none: its own row as before, never merged into whatever
// message happens to be in scope at replay, and its words never suppressed.
/// What a spoken line voices: the relay messages it is the spoken copy of (`origin`), and the `speak` call it is
/// (`call`, `chat_history::speak_call`). Empty: a line of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Provenance {
    pub(crate) origin: Vec<String>,
    pub(crate) call: Option<String>,
    /// Bug note 2026-12-15T02-53-07: the relay input of the one task result this line is the final reply to
    /// (`Tools::with_reply_input`); how the line ends settles that result (`Tools::answer_end`, t3::told). Kept by a
    /// held line, so its later playback still names it. None for every other line.
    pub(crate) answers: Option<String>,
}
thread_local! { static PROVENANCE: std::cell::RefCell<Provenance> = std::cell::RefCell::new(Provenance::default()); }
impl Provenance {
    /// The provenance of the line being said on this thread (inside `scope`; empty outside any).
    pub(crate) fn current() -> Self {
        PROVENANCE.with(|p| p.borrow().clone())
    }
    /// Runs `f` with every line said on this thread during it voicing this provenance: its spoken records name it
    /// (`hook::with_spoken_origin`, `hook::with_spoken_call`), and a line held during it keeps it (`current`). Empty
    /// clears what was in scope. Restores what was set before, so nesting is safe.
    pub(crate) fn scope<R>(&self, f: impl FnOnce() -> R) -> R {
        let before = PROVENANCE.with(|p| std::mem::replace(&mut *p.borrow_mut(), self.clone()));
        struct Restore(Option<Provenance>);
        impl Drop for Restore {
            fn drop(&mut self) { if let Some(b) = self.0.take() { PROVENANCE.with(|p| *p.borrow_mut() = b); } }
        }
        let _restore = Restore(Some(before));
        heimdall_journal::hook::with_spoken_origin(&self.origin, || {
            heimdall_journal::hook::with_spoken_call(self.call.as_deref().unwrap_or(""), f)
        })
    }
}
// ---- end dup1214 held provenance ----
// ---- arrival settle (night 1116) ----
// Toby, 15 Nov 17:31, on the arrival-home notice: "I think it should be slightly slower… Unless it's absolutely
// urgent." The notice still wakes the agent at once (lights and other actions happen then), but the lines of a run no
// words of his woke (the arrival's own reply, a task result meanwhile) wait `ARRIVAL_SETTLE` after the arrival, or
// until he speaks: his voice on a microphone ending (said once he is quiet, `hold::QUIET_AFTER`), or his words reaching
// the agent (they join that wake's note, as quiet-held lines do, so one answer covers both). The agent's `now` (the
// `speak` tool's urgent flag, `NEXT_URGENT`) goes at once. A waiting line then obeys every other hold (a call, Speaking,
// Agent off) and is said within `HELD_FOR` of becoming due, or shown as text and the agent told.
/// How long after an arrival home a notice run's lines wait for Toby to settle in (his "a minute or two").
pub(crate) const ARRIVAL_SETTLE: Duration = Duration::from_secs(90);
/// What a `speak` call returns when its line waits for the arrival settle.
pub(crate) fn held_for_arrival(wait_s: u64) -> String {
    format!("Not spoken yet: {user} just got home, so it waits about {wait_s} s, or until he speaks, and is then said (if he talks to you first it comes back in that turn's note, so answer both at once). If it is urgent, say it again with now set to true.", user = agent::identity::user_start())
}
/// The note for arrival-held lines his words reached first (`Tools::drop_held_speech`): never said or shown, so the
/// agent says them now, with its answer to his words (the `speak` reply said "answer both at once").
pub(crate) fn arrival_note(lines: &[String]) -> String {
    format!("This was never said or shown: it waited because {user} had just got home, and his words came first. Tell it to him now, answering both at once: {}", lines.join(" "), user = agent::identity::user())
}
/// The note for arrival-held lines dropped unsaid (stale, speech stopped, more than four held, Agent or Heimdall off
/// since): now shown as text on the island (`mcp_actions::Host::replay_held`).
pub(crate) fn arrival_dropped_note(lines: &[String]) -> String {
    format!("This was not said: it waited because {user} had just got home, and it could not be said in time (speech was stopped, he was busy, or speech or the agent was off), so it is now shown as text on the island. Do not repeat it aloud unless it still matters when he next talks to you: {}", lines.join(" "), user = agent::identity::user())
}
// ---- end arrival settle ----
/// His address by name ends the call only when no call line ended this long before his line began (review: in a live
/// call he asks Heimdall something in a short lull, and the call must stay on; on 12 Nov he had signed off with three
/// lines of his own, about 10 s, before "Okay, Hanggal, I'm back.").
pub(crate) const ADDRESS_GAP_NS: u64 = 8_000_000_000;
thread_local! {
    /// What `mcp_actions::Host::say_as` is about to queue on this thread: a notice run's line (`Some(None)`) or a
    /// replayed quiet-held one first held then (`Some(Some(at))`). `Tools::speak` takes it under the queue's lock and
    /// records the job before any skip of it can be drained (review: registered after, a skip could miss it).
    pub(crate) static NEXT_NOTICE: std::cell::Cell<Option<Option<u64>>> = const { std::cell::Cell::new(None) };
    /// The `speak` call being said on this thread carries the agent's `now` (`mcp_actions::Host::speak_now`): it is not
    /// held in a call and does not wait for the guests (`hold::TobyVoice::set_urgent`). Taken by `Tools::speak`.
    pub(crate) static NEXT_URGENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// Notice-run speech jobs remembered at most (a reply is a handful of lines).
const NOTICE_JOBS: usize = 64;
/// The note when quiet-held lines went stale unsaid: the agent believed they were queued for speech.
pub(crate) fn quiet_dropped_note(lines: &[String]) -> String {
    format!("This was not said: {user} was talking when it was due and it could not be said within a minute (he kept talking, was on a call, or speech was off), so it stays only as text on the island. Do not repeat it aloud unless it still matters when he next talks to you: {}", lines.join(" "), user = agent::identity::user_start())
}
// ---- end quiet hold ----
#[derive(Default)]
struct RunVoices {
    toby: Vec<(u64, String)>,
    guest: bool,
    /// The utterance ID of the microphone line whose wake (a decider send, a wake key, his name) last woke or steered
    /// this run: the line the island's Stop labels (pipeline/hotkeys.rs).
    line: Option<String>,
    /// Toby pressed Stop on this run's speech: the rest of its replies show on the island unsaid, until his own words
    /// reach the agent again or the run settles (review 5 Nov: the turn's final reply was said right after his Stop).
    stopped: bool,
    /// Which run this is: one more each time a run settles.
    run: u64,
}
/// The run a reply was queued in, and the microphone line that woke or steered it (none: a T3 result, a notice).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RunTag {
    pub(crate) run: u64,
    pub(crate) line: Option<String>,
}
/// Toby's words count for `listen_to` this long after they woke the agent (a wake Agent off never delivered goes
/// stale instead of authorising a later run).
pub(crate) const LISTEN_WORDS_NS: u64 = 600_000_000_000;
const OWN_SOUNDS: usize = 8;
/// About two minutes of speech, sentence by sentence.
const PLAYED: usize = 48;
/// How long echo cancellation stays on after Heimdall's voice stops (its echo tail, and the next sentence of a reply
/// that pauses to synthesize).
pub(crate) const ECHO_CANCEL_TAIL: Duration = Duration::from_secs(3);
use crate::pipeline::echo_guard::Played;
impl Default for SpeechPolicy {
    fn default() -> Self {
        let cue_at_ns = Arc::new(AtomicU64::new(0));
        let player = Mutex::new(default_player(cue_at_ns.clone()));
        // Its own clock: the held cue never opens the wake cue's window, in which a voice is not Toby's turn.
        let held_player = Mutex::new(default_held_player(Arc::new(AtomicU64::new(0))));
        Self { journal: None, held_player, held_cue_ns: AtomicU64::new(0), unlive_line_ns: AtomicU64::new(0), toby_others_ns: AtomicU64::new(0), cue_on: AtomicBool::new(true), speaking_on: AtomicBool::new(true), #[cfg(test)] test_bluetooth: AtomicBool::new(false), #[cfg(test)] test_settle_hold: Default::default(), #[cfg(test)] test_mode_cues: Default::default(), cue_at_ns, player, other_line_ns: AtomicU64::new(0), toby_call_line_ns: AtomicU64::new(0), other_voice: Default::default(), call_gone_ns: AtomicU64::new(0), farewell_ns: AtomicU64::new(0), addressed: Default::default(), call_voice_hook: Default::default(), listening_guests: AtomicBool::new(false), voice_who: Default::default(), own: Default::default(),
            played: Default::default(), echo_cancel_until: AtomicU64::new(0), echo_cancel_off: AtomicBool::new(false), run_voices: Default::default(), word_fixes: Default::default(),
            held: Default::default(), mic_decisions: Default::default(), reply_queued_ns: AtomicU64::new(0), toby_words_ns: AtomicU64::new(0),
            notice_jobs: Default::default(), unsaid: Default::default(),
            arrived_ns: AtomicU64::new(0), toby_spoke_ns: AtomicU64::new(0), unshown: Default::default(), answer_ends: Default::default() }
    }
}
impl SpeechPolicy {
    pub(crate) fn set_cue_enabled(&self, on: bool) {
        self.cue_on.store(on, Ordering::Release);
    }
    pub(crate) fn cue_enabled(&self) -> bool {
        self.cue_on.load(Ordering::Acquire)
    }
    /// Settings `speak_replies` (Speaking on): replies play, so the cue may claim Bluetooth headphones too.
    pub(crate) fn set_speaking(&self, on: bool) {
        self.speaking_on.store(on, Ordering::Release);
    }
    /// Loki came on air (`true`) or went off it: a short sound of its own, every time, both ways (the switch is never
    /// silent). It opens the cue's window like the wake sound, so the microphone hearing it is no turn of Toby's.
    pub(crate) fn mode_cue(&self, private: bool) {
        #[cfg(test)]
        self.test_mode_cues.lock().unwrap().push(private);
        #[cfg(not(test))]
        play_sound(if private { LOKI_ON_SOUND } else { LOKI_OFF_SOUND }, self.cue_at_ns.clone());
    }
    /// A spoken wake went to the agent: the cue plays now (when Wake Sound is on) and its window opens.
    pub(crate) fn wake_sent(&self, now_ns: u64) -> bool {
        // A phone turn (or the phone route) owns Heimdall's output: the ring is not played on the Mac (bug note
        // 2026-11-08T03-36-42); the phone shows its own arrival.
        if crate::remote::phone_owns_output() {
            self.wake_skipped("phone_owns_output"); // bug note 2026-11-21T20-13-04: never silent unexplained
            return false;
        }
        #[cfg(not(test))]
        let bluetooth = speak::route::default_output_is_bluetooth();
        #[cfg(test)]
        let bluetooth = self.test_bluetooth.load(Ordering::Acquire);
        // Whether it plays is the speech gate's rule (bridge/speech_gate.rs `cue_allowed`).
        if let Err(reason) = super::speech_gate::cue_allowed(self.cue_enabled(), bluetooth, self.speaking_on.load(Ordering::Acquire)) {
            if reason != "wake_sound_off" { cue_log("skipped", reason); }
            self.journal_wake("skipped", Some(reason));
            return false;
        }
        self.cue_at_ns.store(now_ns.max(1), Ordering::Release);
        let player = self.player.lock().unwrap().clone();
        player();
        self.journal_wake("played", None);
        true
    }
    // ---- night1130 speech-gate ----
    /// The policy with the speech gate's journal (`Tools::new`); `default()` journals nothing (unit tests).
    pub(crate) fn with_journal(journal: Arc<super::speech_gate::Journal>) -> Self {
        Self { journal: Some(journal), ..Default::default() }
    }
    /// The wake sound played or was skipped, in the one shape (bridge/speech_gate.rs).
    fn journal_wake(&self, outcome: &str, reason: Option<&str>) {
        let Some(journal) = &self.journal else { return };
        let mut record = super::speech_gate::record(super::speech_gate::Line::Wake);
        record["outcome"] = serde_json::json!(outcome);
        record["reason"] = serde_json::json!(reason);
        journal.write("", "", record);
    }
    /// A held line dropped unsaid (stale, superseded, Stop, a cap), in the one shape.
    fn journal_held(&self, text: &str, reason: &str) {
        let Some(journal) = &self.journal else { return };
        let mut record = super::speech_gate::record(super::speech_gate::Line::Held);
        record["outcome"] = serde_json::json!("skipped");
        record["reason"] = serde_json::json!(reason.trim_start_matches("dropped: "));
        record["text"] = serde_json::json!(text);
        journal.write("", "", record);
    }
    // ---- end night1130 speech-gate ----
    // ---- wake sound skipped (bug note 2026-11-21T20-13-04) ----
    /// A wake's sound that will not play: one "Wake sound: skipped: <reason>" line per wake (with Wake Sound off, none:
    /// off is off). Not through `cue_log`, whose limit would fold a second wake's different reason into a count.
    pub(crate) fn wake_skipped(&self, reason: &str) {
        if self.cue_enabled() { eprintln!("Wake sound: skipped: {reason}"); }
        self.journal_wake("skipped", Some(if self.cue_enabled() { reason } else { "wake_sound_off" }));
    }
    // ---- end wake sound skipped ----
    // ---- held-reply cue (night 1115, bug note 2026-11-14T11-58-47) ----
    /// A reply was shown on the island instead of spoken (held in a call, or skipped while he talked): one soft, distinct
    /// sound (`HELD_CUE_SOUND`) so it never vanishes silently (11:55–11:58: four answers sat on the island unheard and he
    /// thought Heimdall had broken). At most one per `HELD_CUE_EVERY`; plays with Wake Sound off too, and obeys the
    /// wake cue's Bluetooth rule; and an utterance wholly inside it is Heimdall's own sound (`cue_covers`). Whether it played.
    pub(crate) fn held_cue(&self, now_ns: u64) -> bool {
        if crate::remote::phone_owns_output() {
            return false;
        }
        #[cfg(not(test))]
        let bluetooth = speak::route::default_output_is_bluetooth();
        #[cfg(test)]
        let bluetooth = self.test_bluetooth.load(Ordering::Acquire);
        // Not the Wake Sound switch (review: with it off a held reply would vanish silently); only the Bluetooth rule.
        if super::speech_gate::cue_allowed(true, bluetooth, self.speaking_on.load(Ordering::Acquire)).is_err() {
            return false;
        }
        let last = self.held_cue_ns.load(Ordering::Acquire);
        if last != 0 && now_ns.saturating_sub(last) < HELD_CUE_EVERY.as_nanos() as u64 {
            return false;
        }
        self.held_cue_ns.store(now_ns.max(1), Ordering::Release);
        // Words lying wholly inside it are its sound on the microphone (`cue_covers`); a voice starting then is still
        // Toby's (unlike the wake cue's window: the held line may wait for his pause right after).
        self.own_sound_until(now_ns, now_ns + HELD_CUE_SOUNDING.as_nanos() as u64, now_ns + CUE_WINDOW.as_nanos() as u64);
        let player = self.held_player.lock().unwrap().clone();
        player();
        true
    }
    /// Tests swap the held cue's player.
    #[cfg(test)]
    pub(crate) fn set_held_player(&self, player: CuePlayer) {
        *self.held_player.lock().unwrap() = player;
    }
    // ---- end held-reply cue ----
    /// The cue is sounding (or its tail is) at `at_ns`, host clock.
    pub(crate) fn cue_sounding(&self, at_ns: u64) -> bool {
        let start = self.cue_at_ns.load(Ordering::Acquire);
        start != 0 && at_ns >= start && at_ns - start <= CUE_WINDOW.as_nanos() as u64
    }
    /// An utterance from `start_ns` to `end_ns` (host clock) lies wholly inside the cue's window: it is the cue on the
    /// microphone, not Toby.
    pub(crate) fn cue_covers(&self, start_ns: u64, end_ns: u64) -> bool {
        start_ns <= end_ns && ((self.cue_sounding(start_ns) && self.cue_sounding(end_ns))
            || self.own.lock().unwrap().iter().any(|&(from, sounding, to)| from <= start_ns && start_ns <= sounding && end_ns <= to))
    }
    /// Heimdall's own sound reaches the microphone from `start_ns` to `end_ns`: a microphone utterance lying wholly
    /// inside it is that sound, archived only (`cue_covers`).
    #[cfg(test)]
    pub(crate) fn own_sound(&self, start_ns: u64, end_ns: u64) {
        self.own_sound_until(start_ns, end_ns, end_ns);
    }
    /// An acknowledgement's span (voice_bank.rs): it opens at `start_ns`, sounds until `sounding_ns` (its last sample)
    /// and closes its tail at `end_ns`. Words lying wholly inside it are its echo only if they began while it sounded.
    /// Words that begin after its last sample are Toby's by time (review 23 Oct, finding 2: "No, wait" 0.2 s after
    /// "On it." was thrown away); the text guard still catches a late echo of its words (pipeline/echo_guard.rs).
    pub(crate) fn own_sound_until(&self, start_ns: u64, sounding_ns: u64, end_ns: u64) {
        let mut own = self.own.lock().unwrap();
        let sounding = sounding_ns.max(start_ns);
        own.push_back((start_ns, sounding, end_ns.max(sounding)));
        while own.len() > OWN_SOUNDS {
            own.pop_front();
        }
    }
    /// The speaker started playing `text` at `at_ns` (host clock). Through speakers (`speakers`) it is the echo guard's
    /// reference until it ends; through headphones there is no echo and nothing is kept. Either way the sentence before
    /// it has ended.
    pub(crate) fn sentence_started(&self, text: &str, at_ns: u64, speakers: bool) {
        let mut played = self.played.lock().unwrap();
        if let Some(last) = played.back_mut().filter(|p| p.end_ns == u64::MAX) {
            last.end_ns = at_ns.max(last.start_ns);
        }
        if speakers && !text.trim().is_empty() {
            played.push_back(Played { start_ns: at_ns, end_ns: u64::MAX, text: text.into() });
            while played.len() > PLAYED {
                played.pop_front();
            }
        }
        if speakers {
            self.want_echo_cancel(at_ns, ECHO_CANCEL_TAIL);
        }
    }
    /// Heimdall's voice stopped at `at_ns`: the playing sentence ends, and echo cancellation stays a tail longer.
    pub(crate) fn voice_stopped(&self, at_ns: u64) {
        let mut played = self.played.lock().unwrap();
        if let Some(last) = played.back_mut().filter(|p| p.end_ns == u64::MAX) {
            last.end_ns = at_ns.max(last.start_ns);
            drop(played);
            self.want_echo_cancel(at_ns, ECHO_CANCEL_TAIL);
        }
    }
    /// Sentences played through speakers that may overlap `start_ns..end_ns` with their lead and tail.
    pub(crate) fn played_around(&self, start_ns: u64, end_ns: u64) -> Vec<Played> {
        use crate::pipeline::echo_guard::{LEAD_NS, TAIL_NS};
        self.played.lock().unwrap().iter()
            .filter(|p| p.start_ns <= end_ns.saturating_add(LEAD_NS) && p.end_ns.saturating_add(TAIL_NS) >= start_ns)
            .cloned().collect()
    }
    /// Settings `echo_cancel_off` is not set.
    pub(crate) fn echo_cancel_on(&self) -> bool {
        !self.echo_cancel_off.load(Ordering::Acquire)
    }
    pub(crate) fn set_echo_cancel_off(&self, off: bool) {
        self.echo_cancel_off.store(off, Ordering::Release);
    }
    /// Echo cancellation is wanted from now until `at_ns + for_`.
    pub(crate) fn want_echo_cancel(&self, at_ns: u64, for_: Duration) {
        self.echo_cancel_until.fetch_max(at_ns.saturating_add(for_.as_nanos() as u64), Ordering::AcqRel);
    }
    /// Whether echo cancellation is wanted at `now_ns` by what played: a sentence is playing through speakers, or one
    /// ended less than `ECHO_CANCEL_TAIL` ago. (Speech queued or synthesizing also wants it: bridge/echo_cancel.rs.)
    pub(crate) fn echo_cancel_wanted(&self, now_ns: u64) -> bool {
        !self.echo_cancel_off.load(Ordering::Acquire)
            && (self.played.lock().unwrap().back().is_some_and(|p| p.end_ns == u64::MAX)
                || now_ns < self.echo_cancel_until.load(Ordering::Acquire))
    }
    /// A live person's call line with words ended at `end_ns` (host clock). The app goes through `call_line`.
    pub(crate) fn other_line(&self, end_ns: u64) {
        self.other_line_ns.fetch_max(end_ns, Ordering::AcqRel);
    }
    // ---- live call (night 1115, Toby 14 Nov 19:03) ----
    /// A call app's line with words ended at `end_ns`. It is a live conversation (`other_line`) when its speaker is a
    /// person Toby named (`named`), or he talked to someone other than Heimdall within `LIVE_EXCHANGE_NS` before it;
    /// otherwise it is app audio (a stream, a video in Discord) and holds nothing, until he answers it
    /// (`toby_talked_to_others`). 14 Nov 19:01–19:03: a foreign-language stream in Discord ("Speaker Sat 14 Nov 18h
    /// #1"), after his friend left at 18:44, kept him "on a call" line by line. Whether it counted as live.
    pub(crate) fn call_line(&self, end_ns: u64, named: bool) -> bool {
        let toby = self.toby_others_ns.load(Ordering::Acquire);
        let exchange = toby != 0 && end_ns.saturating_sub(toby) <= LIVE_EXCHANGE_NS;
        if named || exchange {
            self.other_line(end_ns);
            true
        } else {
            self.unlive_line_ns.fetch_max(end_ns, Ordering::AcqRel);
            false
        }
    }
    /// Toby's line that ended at `end_ns` was said to someone other than Heimdall (the decider: not for Heimdall). A
    /// call line within `LIVE_EXCHANGE_NS` before it was a conversation after all.
    pub(crate) fn toby_talked_to_others(&self, end_ns: u64) {
        self.toby_others_ns.fetch_max(end_ns, Ordering::AcqRel);
        let unlive = self.unlive_line_ns.load(Ordering::Acquire);
        if unlive != 0 && end_ns.saturating_sub(unlive) <= LIVE_EXCHANGE_NS {
            self.other_line(unlive);
        }
    }
    /// The call audio at `at_ns` is app audio, not people talking with him: its latest line showed no live
    /// conversation and no live line ended within `CONVERSATION_NS` (review: a named friend talking while a stream
    /// plays in the same call keeps holding and cutting Heimdall). Voices on it then neither keep a call going nor
    /// hold or cut Heimdall.
    fn audio_only(&self, at_ns: u64) -> bool {
        let live = self.other_line_ns.load(Ordering::Acquire);
        self.unlive_line_ns.load(Ordering::Acquire) > live && (live == 0 || at_ns.saturating_sub(live) > CONVERSATION_NS)
    }
    // ---- end live call ----
    /// Toby is in a conversation at `now_ns` (host clock): a call line ended at most `CONVERSATION_NS` before, or another
    /// participant is talking on a call source now; no goodbye closed it since, and a call source is still running.
    pub(crate) fn in_conversation(&self, now_ns: u64) -> bool {
        let last = self.other_line_ns.load(Ordering::Acquire);
        let farewell = self.farewell_ns.load(Ordering::Acquire);
        let gone = self.call_gone_ns.load(Ordering::Acquire);
        // The last call source stopped a moment ago and nothing was heard on one since: the call is over.
        if gone != 0 && gone >= last && now_ns.saturating_sub(gone) >= CALL_SOURCE_GONE.as_nanos() as u64 {
            return false;
        }
        let heard = last != 0 && now_ns >= last
            && decide::send::call_active_within(Some(last), (farewell != 0).then_some(farewell), now_ns, CONVERSATION_NS);
        heard || self.other_talking(now_ns)
    }
    /// Another participant is talking on a call source at `now_ns`: a voice begun after any goodbye (the goodbye's own
    /// words end before it is known), open at most `OPEN_VOICE_MAX`.
    fn other_talking(&self, now_ns: u64) -> bool {
        if self.audio_only(now_ns) {
            return false;
        }
        let farewell = self.farewell_ns.load(Ordering::Acquire);
        self.other_voice.lock().unwrap().values().any(|&from| {
            from > farewell.saturating_add(decide::send::FAREWELL_SLACK_NS) && now_ns >= from && now_ns - from <= OPEN_VOICE_MAX.as_nanos() as u64
        })
    }
    /// Another participant's voice on call source `source` started at `at_ns` (`Some`) or ended (`None`): the call is
    /// live while it is open (a long turn whose words are not in yet).
    /// The app hears of it (`set_call_voice_hook`) after the lock is released: a voice begun before a goodbye is not
    /// the call going on and is not reported.
    pub(crate) fn other_voice(&self, source: &str, at_ns: Option<u64>) {
        let report = {
            let mut open = self.other_voice.lock().unwrap();
            match at_ns {
                // App audio (`audio_only`) is not reported: no reply waits for a stream's gap, none is cut by it.
                Some(at) => { open.insert(source.to_owned(), at.max(1)); (!self.audio_only(at.max(1)) && at.max(1) > self.farewell_ns.load(Ordering::Acquire).saturating_add(decide::send::FAREWELL_SLACK_NS)).then_some(Some(at.max(1))) }
                None => { self.voice_who.lock().unwrap().remove(source); open.remove(source).map(|_| None) }
            }
        };
        if let Some(at) = report { self.call_voice(source, at); }
    }
    /// When the voice open on call source `source` began (host clock), if one is.
    pub(crate) fn voice_open_since(&self, source: &str) -> Option<u64> {
        self.other_voice.lock().unwrap().get(source).copied()
    }
    /// Whether a guest is listened to now (`listen_to`): the call's cut-off is gated on who talks (call_interrupt.rs).
    pub(crate) fn set_listening_guests(&self, on: bool) {
        let mut verdicts = self.voice_who.lock().unwrap();
        verdicts.clear();
        self.listening_guests.store(on, Ordering::Release);
    }
    /// Keep close, relabel and listening changes out until the queue has
    /// reserved the cut. The closure must not call back into speech policy.
    pub(super) fn with_guest_voice(&self, source: &str, at: u64, name: &str, reserve: impl FnOnce() -> bool) -> bool {
        use super::call_interrupt::CallVoiceWho;
        let open = self.other_voice.lock().unwrap();
        let verdicts = self.voice_who.lock().unwrap();
        self.listening_guests() && open.get(source) == Some(&at)
            && matches!(verdicts.get(source), Some((start, CallVoiceWho::MayInterrupt(who))) if *start == at && who == name)
            && reserve()
    }
    pub(crate) fn listening_guests(&self) -> bool {
        self.listening_guests.load(Ordering::Acquire)
    }
    /// The speaker tracker's verdict `who` on the voice that began at `at_ns` on call source `source`. Ignored unless
    /// that voice is the one open there now.
    pub(crate) fn voice_attributed(&self, source: &str, at_ns: u64, who: super::call_interrupt::CallVoiceWho) {
        let open = self.other_voice.lock().unwrap();
        if open.get(source) == Some(&at_ns) {
            self.voice_who.lock().unwrap().insert(source.to_owned(), (at_ns, who));
        }
    }
    /// The latest verdict on the voice that began at `at_ns` on `source` (`Pending` when none came yet).
    pub(crate) fn voice_who(&self, source: &str, at_ns: u64) -> super::call_interrupt::CallVoiceWho {
        match self.voice_who.lock().unwrap().get(source) {
            Some((at, who)) if *at == at_ns => who.clone(),
            _ => super::call_interrupt::CallVoiceWho::Pending,
        }
    }
    /// The app's reaction to a voice on a call source: the guest barge-in (bridge/speech.rs `install_call_voice_hook`).
    pub(crate) fn set_call_voice_hook(&self, hook: Option<CallVoiceHook>) {
        *self.call_voice_hook.lock().unwrap() = hook;
    }
    fn call_voice(&self, source: &str, at_ns: Option<u64>) {
        let hook = self.call_voice_hook.lock().unwrap().clone();
        if let Some(hook) = hook { hook(source, at_ns); }
    }
    /// Heimdall's voice level for a line queued at `now_ns`: lower while Toby is in a call (`CALL_VOICE_GAIN`).
    pub(crate) fn voice_gain(&self, now_ns: u64) -> f32 {
        if self.in_conversation(now_ns) { CALL_VOICE_GAIN } else { 1. }
    }
    /// A call source started: a call can be running.
    pub(crate) fn call_source_added(&self) {
        self.call_gone_ns.store(0, Ordering::Release);
    }
    /// Call source `source` was removed at `at_ns`; `stopped`: its app stopped playing (not a stalled tap, App Audio
    /// switched off or sleep, after which the call may go on unheard); `any_left`: another call source is still
    /// running. Stopped with none left, the call ends `CALL_SOURCE_GONE` later unless one comes back.
    pub(crate) fn call_source_removed(&self, source: &str, stopped: bool, any_left: bool, at_ns: u64) {
        if self.other_voice.lock().unwrap().remove(source).is_some() { self.call_voice(source, None); }
        if stopped && !any_left {
            self.call_gone_ns.store(at_ns.max(1), Ordering::Release);
        }
    }
    /// A goodbye in the call ended at `end_ns`: replies are spoken again (29 Oct 22:28, held "in a call" after he left).
    pub(crate) fn farewell(&self, end_ns: u64) {
        self.farewell_ns.fetch_max(end_ns, Ordering::AcqRel);
    }
    // ---- address ends the call (lane S, night 1113, bug note 2026-11-12T17-36-58) ----
    /// Nobody else spoke on a call source from `since_ns` (the start of Toby's line) to `now_ns`: no call line ended
    /// in that span and no other voice is open now. His address by name then ends the conversation
    /// (`Pipeline::call_goodbye`).
    pub(crate) fn nobody_else_since(&self, since_ns: u64, now_ns: u64) -> bool {
        self.other_line_ns.load(Ordering::Acquire).saturating_add(ADDRESS_GAP_NS) < since_ns && !self.other_talking(now_ns)
    }
    /// Toby's own line to the call (in a call, not addressed to Heimdall) ended at `end_ns`.
    pub(crate) fn toby_call_line(&self, end_ns: u64) {
        self.toby_call_line_ns.fetch_max(end_ns, Ordering::AcqRel);
    }
    /// His address by name, whose line began at `since_ns`, ends the call: nobody else spoke (`nobody_else_since`), and
    /// either he himself said nothing to the call for `ADDRESS_GAP_NS` before it or the line says he is back
    /// (`back`, `decide::send::says_back`). Review of the night pass (13 Nov, non-blocker 2): "Heimdall, …" asked
    /// after ten seconds of his own talk to friends must not end a call still going on.
    pub(crate) fn address_ends_call(&self, since_ns: u64, now_ns: u64, back: bool) -> bool {
        self.nobody_else_since(since_ns, now_ns)
            && (back || self.toby_call_line_ns.load(Ordering::Acquire).saturating_add(ADDRESS_GAP_NS) < since_ns)
    }
    // ---- end address ends the call ----
    /// The latest own-sound span (tests).
    #[cfg(test)]
    pub(crate) fn last_own_sound(&self) -> Option<(u64, u64)> {
        self.own.lock().unwrap().back().map(|&(from, _, to)| (from, to))
    }
    /// Host clock of the last cue's play request (0: none).
    #[cfg(test)]
    pub(crate) fn cue_at(&self) -> u64 {
        self.cue_at_ns.load(Ordering::Acquire)
    }
    /// The last call line ended at `end_ns`, earlier ones included (tests: time passing).
    #[cfg(test)]
    pub(crate) fn test_last_line(&self, end_ns: u64) {
        self.other_line_ns.store(end_ns, Ordering::Release);
    }
    /// Toby addressed Heimdall by name and that wake went out: the run it starts (or steers) may answer aloud.
    pub(crate) fn addressed_wake(&self) {
        self.addressed.store(true, Ordering::Release);
    }
    /// The current run may answer aloud in a conversation (Toby addressed Heimdall by name).
    pub(crate) fn addressed_now(&self) -> bool {
        self.addressed.load(Ordering::Acquire)
    }
    /// The flag itself, for the skipped reply's retry: it wakes the agent from its own thread after the addressed run
    /// settled, and its answer may be spoken in the call (bug notes 2026-11-04T20-52-24, 2026-11-05T00-14-40).
    pub(crate) fn addressed_flag(&self) -> Arc<AtomicBool> {
        self.addressed.clone()
    }
    /// Toby's latest words that woke the current run, if his did (the Stop button's evidence).
    pub(crate) fn run_words(&self) -> Option<String> {
        self.run_voices.lock().unwrap().toby.last().map(|(_, w)| w.clone())
    }
    /// Toby's microphone line `id` woke or steered the current run (`Pipeline::dispatch_pending`).
    pub(crate) fn line_woke(&self, id: &str) {
        self.run_voices.lock().unwrap().line = Some(id.to_owned());
    }
    /// The current run (a number that changes each time a run settles) and the microphone line that woke or steered
    /// it: what a reply queued now belongs to (`Tools::run_speech`).
    pub(crate) fn run_tag(&self) -> RunTag {
        let v = self.run_voices.lock().unwrap();
        RunTag { run: v.run, line: v.line.clone() }
    }
    /// Toby pressed Stop on speech of run `run`: if it is still the current run, its later replies are shown unsaid.
    pub(crate) fn stop_run(&self, run: u64) {
        let mut v = self.run_voices.lock().unwrap();
        if v.run == run { v.stopped = true; }
    }
    /// Toby stopped the current run's speech: its later replies are shown, not said.
    pub(crate) fn run_stopped(&self) -> bool {
        self.run_voices.lock().unwrap().stopped
    }
    /// The agent's run settled (or was stopped, or the agent started): the next run is not addressed until told.
    pub(crate) fn run_settled(&self) {
        #[cfg(test)]
        {
            let mut hold = self.test_settle_hold.lock().unwrap();
            if hold.0 { hold.1 = true; return; }
        }
        self.addressed.store(false, Ordering::Release);
        let mut v = self.run_voices.lock().unwrap();
        *v = RunVoices { run: v.run.wrapping_add(1), ..RunVoices::default() };
    }
    /// Tests: hold the next settles (`test_settle_hold`) until `test_release_settle`.
    #[cfg(test)]
    pub(crate) fn test_hold_settle(&self) { *self.test_settle_hold.lock().unwrap() = (true, false); }
    /// Tests: settles flow again; one that arrived while held happens now. Returns whether one did.
    #[cfg(test)]
    pub(crate) fn test_release_settle(&self) -> bool {
        let pending = std::mem::take(&mut *self.test_settle_hold.lock().unwrap()).1;
        if pending { self.run_settled(); }
        pending
    }
    /// Toby's own words (his microphone lines or a typed message) went to the agent at `at_ns`.
    pub(crate) fn toby_woke(&self, words: &str, at_ns: u64) {
        self.toby_words_ns.fetch_max(at_ns, Ordering::AcqRel);
        let mut v = self.run_voices.lock().unwrap();
        // He spoke to Heimdall again after a Stop: the answer to these words is said.
        v.stopped = false;
        self.word_fixes.lock().unwrap().owner_woke(at_ns);
        v.toby.push((at_ns, words.chars().take(2000).collect()));
        let drop = v.toby.len().saturating_sub(16);
        v.toby.drain(..drop);
    }
    /// A line that is not Toby's (a guest's) woke or steered the agent.
    pub(crate) fn guest_woke(&self) {
        self.run_voices.lock().unwrap().guest = true;
        self.word_fixes.lock().unwrap().cancel();
    }
    pub(crate) fn recognition_word(&self, data: &std::path::Path, action: &str, word: &str, now: u64) -> anyhow::Result<String> {
        let v = self.run_voices.lock().unwrap();
        let Some((at, words)) = v.toby.last().filter(|(at, _)| !v.guest && !v.stopped && now.saturating_sub(*at) <= LISTEN_WORDS_NS) else {
            anyhow::bail!("A fresh owner-only turn is required");
        };
        self.word_fixes.lock().unwrap().apply(data, action, word, *at, words)
    }
    /// Whether `listen_to` may change `target`'s listening now: only in a run Toby's own microphone or typed words
    /// woke, never one a guest's words woke or steered; turning it on only when those words ask to listen to
    /// `target` by name or as him, her or them ("listen to Vim", "posłuchaj go"), not to stop. Turning it off, and
    /// joining another voice to a listened guest (`target` None), need only his wake. The error is the tool's answer.
    pub(crate) fn listen_change(&self, on: Option<&str>, now_ns: u64) -> Result<(), String> { self.listen_change_among(on, &[], now_ns) }
    // ---- night1203 persona-listen ---- `listen_change` with the call's current speaker labels, so a name he said
    // that the transcript spelled otherwise ("Fosta" for Foster) still counts (`listen_ask`); two sound-alike
    // speakers: the answer asks which one.
    pub(crate) fn listen_change_among(&self, on: Option<&str>, speakers: &[String], now_ns: u64) -> Result<(), String> {
        let v = self.run_voices.lock().unwrap();
        if v.guest {
            return Err(format!("NOT_ALLOWED: a guest's words woke or steered this turn, so it cannot change who you listen to. Finish this turn; {} can say it again after it.", agent::identity::user_start()));
        }
        let fresh: Vec<&str> = v.toby.iter().filter(|(at, _)| now_ns.saturating_sub(*at) <= LISTEN_WORDS_NS).map(|(_, w)| w.as_str()).collect();
        if fresh.is_empty() {
            return Err(format!("NOT_ALLOWED: only {}'s own words can change who you listen to, and none woke this turn.", agent::identity::user()));
        }
        if let Some(target) = on {
            let asks: Vec<ListenAsk> = fresh.iter().map(|w| listen_ask(w, target, speakers)).collect();
            if !asks.contains(&ListenAsk::Yes) {
                if let Some(ListenAsk::Unclear(names)) = asks.iter().find(|a| matches!(a, ListenAsk::Unclear(_))) {
                    return Err(format!("ASK_WHICH: the name {} said sounds like more than one speaker in this call ({}). Ask him which one he means, in one short question, then call listen_to with that speaker.", agent::identity::user(), names.join(", ")));
                }
                return Err(format!("NOT_ALLOWED: {}'s words in this turn did not ask you to listen to them. Act on a guest only when he says so himself (\"listen to Vim\").", agent::identity::user_start()));
            }
        }
        Ok(())
    }
    /// Stop or Toby talking over Heimdall: held lines are not said later (night 1127: nothing replays after a Stop).
    /// (A typed message keeps them: `Tools::stop_speech`.)
    /// An arrival-held line was never shown, so it is shown as text instead (`take_unshown`), not lost (review n16).
    pub(crate) fn drop_held(&self, reason: &str, now_ns: u64) {
        self.drop_held_as(reason, now_ns, super::speech_gate::Reach::Quiet)
    }
    /// `drop_held`, and how it ends a held line that answers a task result: `Quiet` for his Stop or Speaking off,
    /// `Unheard` when he talked over Heimdall (bug note 2026-12-15T02-53-07).
    pub(crate) fn drop_held_as(&self, reason: &str, now_ns: u64, how: super::speech_gate::Reach) {
        let lines: Vec<HeldLine> = self.held.lock().unwrap().drain(..).collect();
        for line in lines {
            held_log(reason, now_ns.saturating_sub(line.held_ns));
            self.journal_held(&line.text, reason);
            self.answer_ended(&line, how);
            crate::chat_history::withdrawn(&line.text);
            if line.arrival { self.unshown.lock().unwrap().push(line.text); }
        }
    }
    /// A held line dropped unsaid from a cap: an arrival-held one was never shown, so it is shown and the agent told
    /// (`take_unshown`); a quiet-held one was shown when held, and the agent learns it stayed text (`take_unsaid`).
    fn dropped_unsaid(&self, line: HeldLine) {
        self.answer_ended(&line, super::speech_gate::Reach::Unheard);
        if line.arrival { self.unshown.lock().unwrap().push(line.text); }
        else if line.quiet { self.unsaid.lock().unwrap().push(line.text); }
    }
    /// A reply was queued for speech at `at_ns`: lines held before it are superseded.
    pub(crate) fn reply_queued(&self, at_ns: u64) {
        self.reply_queued_ns.fetch_max(at_ns, Ordering::AcqRel);
    }
    /// Lines are held for after the conversation (one lock, nothing else: checked on every capture event).
    pub(crate) fn has_held(&self) -> bool {
        !self.held.lock().unwrap().is_empty()
    }
    /// Arrival-held lines dropped unsaid wait to be shown (`take_unshown`): `replay_held` must run for them too.
    pub(crate) fn has_unshown(&self) -> bool {
        !self.unshown.lock().unwrap().is_empty()
    }
    /// The held lines to say now, taken once, oldest first, each with whether Toby asked for it (`Due::addressed`).
    /// Stale and superseded lines are dropped first, each with a log line. Of the lines held before Toby's latest words
    /// reached the agent, the newest is said now even in a conversation (he is talking to Heimdall) and the older are
    /// dropped; the rest wait for the conversation to end. Nothing while `may_speak` is false (he is talking, Speaking
    /// or the agent is off, Heimdall is already speaking).
    #[cfg(test)]
    pub(crate) fn due_held(&self, now_ns: u64, may_speak: bool) -> Vec<Due> {
        self.due_held_with(now_ns, may_speak, true, false)
    }
    /// `due_held`, with `quiet_ok` false while a skipped reply's latch is up: quiet-held lines wait then (they would be
    /// skipped again at once); lines held in a conversation go as before.
    pub(crate) fn due_held_with(&self, now_ns: u64, may_speak: bool, quiet_ok: bool, awaiting_final: bool) -> Vec<Due> {
        let reply = self.reply_queued_ns.load(Ordering::Acquire);
        let words = self.toby_words_ns.load(Ordering::Acquire);
        let mut held = self.held.lock().unwrap();
        // Arrival settle: a line that came due (the settle passed, or he spoke after it was held) is from now an ordinary
        // quiet-held line, its minute counted from when it came due.
        let spoke = self.toby_spoke_ns.load(Ordering::Acquire).max(words);
        for line in held.iter_mut().filter(|l| l.not_before != 0) {
            let due_at = if spoke > line.held_ns { spoke.min(line.not_before) } else { line.not_before };
            if now_ns >= due_at {
                held_log("due: the arrival settle is over", now_ns.saturating_sub(line.held_ns));
                line.held_ns = due_at;
                line.not_before = 0;
            }
        }
        let mut unsaid = vec![];
        let mut unshown = vec![];
        held.retain(|line| {
            let age = now_ns.saturating_sub(line.held_ns);
            let reason = if line.not_before != 0 { if line.permit.check().is_err() { Some("dropped: Agent or Heimdall was off since") } else { None } }
                else if age > HELD_FOR.as_nanos() as u64 { Some("dropped: stale") }
                // A quiet-held line is not superseded by a newer reply: the rest of its own reply comes after it.
                else if !line.quiet && reply > line.held_ns { Some("dropped: a newer reply was spoken") }
                else if line.permit.check().is_err() { Some("dropped: Agent or Heimdall was off since") }
                else { None };
            if let Some(reason) = reason {
                held_log(reason, age);
                self.journal_held(&line.text, reason);
                // Agent or Heimdall Off is his own quiet; stale or superseded, the line was missed.
                self.answer_ended(line, if reason == "dropped: Agent or Heimdall was off since" { super::speech_gate::Reach::Quiet } else { super::speech_gate::Reach::Unheard });
                // Never said: the chat panel marks the reply "not heard" (night 1115).
                crate::chat_history::withdrawn(&line.text);
                // An arrival-held line was never shown: whatever dropped it (stale, Agent or Heimdall off since), it is
                // shown now and the agent told (`take_unshown`, review n16).
                if line.arrival { unshown.push(line.text.clone()); }
                // The agent believes a quiet-held line was queued for speech: it learns it stayed text (`take_unsaid`).
                else if line.quiet && reason == "dropped: stale" { unsaid.push(line.text.clone()); }
            }
            reason.is_none()
        });
        self.unsaid.lock().unwrap().extend(unsaid);
        self.unshown.lock().unwrap().extend(unshown);
        // His words came after these held-in-a-conversation lines: only the newest is still worth saying. (Quiet-held
        // lines go into his wake's note instead: `take_quiet`.)
        let asked: Vec<usize> = held.iter().enumerate().filter(|(_, l)| !l.quiet && words > l.held_ns).map(|(i, _)| i).collect();
        for &i in asked.iter().rev().skip(1) {
            if let Some(line) = held.remove(i) {
                held_log("dropped: a newer held line is said for the user's words", now_ns.saturating_sub(line.held_ns));
                self.journal_held(&line.text, "dropped: a newer held line is said for the user's words");
                self.answer_ended(&line, super::speech_gate::Reach::Unheard);
                crate::chat_history::withdrawn(&line.text);
            }
        }
        if held.is_empty() || !may_speak {
            return vec![];
        }
        // Night 1127: a call holds nothing (bug note 2026-11-27T13-11-43); a line held for his silence or the arrival
        // settle is said once he is quiet, in a call or not.
        // Reserve interrupted notices for the pending question. Arrival news has
        // never been offered and still goes out as soon as the user falls quiet.
        let retry_reserved = awaiting_final || std::sync::Arc::strong_count(&self.mic_decisions) > 1;
        let (due, wait): (Vec<HeldLine>, Vec<HeldLine>) = held.drain(..).partition(|l| {
            l.not_before == 0 && (!l.quiet || (quiet_ok && (l.arrival || !retry_reserved)))
        });
        held.extend(wait);
        due.into_iter().map(|line| Due { addressed: !line.quiet && words > line.held_ns, line }).collect()
    }
    // ---- quiet hold (lane S, night 1113): a notice's reply waits for Toby's silence ----
    pub(crate) fn mic_decision(&self) -> std::sync::Arc<()> {
        let _held = self.held.lock().unwrap();
        self.mic_decisions.clone()
    }
    /// Weak watcher for `mic_decisions` so `Tools::after_skip` can yield to an in-flight mic decision or wake
    /// (`strong_count() > 1`) without holding a strong claim itself ().
    pub(crate) fn mic_decisions_watcher(&self) -> std::sync::Weak<()> {
        std::sync::Arc::downgrade(&self.mic_decisions)
    }
    /// The current run has no words of Toby's in it: a task result, a notice, a T3 completion or a scheduled wake woke
    /// it, and neither his microphone, his typing, a guest nor his address by name steered it since.
    pub(crate) fn notice_run(&self) -> bool {
        let v = self.run_voices.lock().unwrap();
        v.toby.is_empty() && v.line.is_none() && !v.guest && !self.addressed.load(Ordering::Acquire)
    }
    /// Speech job `job` belongs to a notice run (or replays a quiet-held line first held at `first_held`): if Toby is
    /// talking when it would play, it is held for his silence, not skipped (`hold_quiet`).
    pub(crate) fn notice_job(&self, job: u64, language: &str, permit: &agent::delivery::DeliveryPermit, first_held: Option<u64>) {
        let mut jobs = self.notice_jobs.lock().unwrap();
        // Bounded: a job whose event never came (a retired queue) is forgotten with the oldest.
        if jobs.len() >= NOTICE_JOBS {
            if let Some(&oldest) = jobs.keys().min() { jobs.remove(&oldest); }
        }
        jobs.insert(job, NoticeJob { language: language.into(), permit: permit.clone(), first_held, provenance: Provenance::current() });
    }
    /// Job `job` settled (said, cancelled, failed or skipped): its notice record, if it had one.
    pub(crate) fn forget_job(&self, job: u64) -> Option<NoticeJob> {
        self.notice_jobs.lock().unwrap().remove(&job)
    }
    /// A notice run's line was skipped at `now_ns` because Toby was talking: it is held and said once he has been
    /// quiet for a moment (`due_held`, `hold::QUIET_AFTER`), obeying the conversation hold, Speaking and Agent off,
    /// within `HELD_FOR` of when it was first due. At most `HELD_LINES` with the conversation's held lines.
    pub(crate) fn hold_quiet(&self, text: &str, job: NoticeJob, now_ns: u64) {
        let mut held = self.held.lock().unwrap();
        held.push_back(HeldLine { text: text.into(), language: job.language, held_ns: job.first_held.unwrap_or(now_ns), permit: job.permit, turn: None, quiet: true, not_before: 0, arrival: false, provenance: job.provenance });
        // Past the cap the oldest quiet line goes first (a reply to his words held for after a call is kept), and the
        // agent is told it stayed text.
        while held.len() > HELD_LINES {
            let at = held.iter().position(|l| l.quiet).unwrap_or(0);
            if let Some(oldest) = held.remove(at) {
                held_log("dropped: more than four held", now_ns.saturating_sub(oldest.held_ns));
                self.journal_held(&oldest.text, "dropped: more than four held");
                self.dropped_unsaid(oldest);
            }
        }
    }
    /// Toby's words reached the agent: the quiet-held lines are not said on their own; they join his wake's note so one
    /// answer covers both (Toby 12 Nov 06:55). Taken once, oldest first: the lines shown when held, then the
    /// arrival-held lines, never said or shown (`arrival_note`, review n16).
    pub(crate) fn take_quiet(&self) -> (Vec<String>, Vec<String>) {
        let mut held = self.held.lock().unwrap();
        let (quiet, rest): (Vec<HeldLine>, Vec<HeldLine>) = held.drain(..).partition(|l| l.quiet);
        held.extend(rest);
        for line in &quiet {
            self.journal_held(&line.text, "carried in the user's wake");
            // The answer to his words is not this result's own reply: a miss for that result.
            self.answer_ended(line, super::speech_gate::Reach::Unheard);
        }
        let (arrival, shown): (Vec<HeldLine>, Vec<HeldLine>) = quiet.into_iter().partition(|l| l.arrival);
        (shown.into_iter().map(|l| l.text).collect(), arrival.into_iter().map(|l| l.text).collect())
    }
    /// Bug note 2026-12-15T02-53-07: a held line will never be said; if it answers a task result, how that ends it.
    fn answer_ended(&self, line: &HeldLine, how: super::speech_gate::Reach) {
        if let Some(answers) = &line.provenance.answers {
            self.answer_ends.lock().unwrap().push((answers.clone(), how, line.text.clone()));
        }
    }
    /// Held lines answering a task result that ended unsaid since the last call (`answer_ended`).
    pub(crate) fn take_answer_ends(&self) -> Vec<(String, super::speech_gate::Reach, String)> {
        std::mem::take(&mut *self.answer_ends.lock().unwrap())
    }
    /// Whether job `job` is a notice run's, so a skip while Toby talks holds it for his silence (`hold_quiet`).
    pub(crate) fn is_notice_job(&self, job: u64) -> bool {
        self.notice_jobs.lock().unwrap().contains_key(&job)
    }
    /// Quiet-held lines that went stale unsaid since the last call, for one note to the agent.
    pub(crate) fn take_unsaid(&self) -> Vec<String> {
        std::mem::take(&mut *self.unsaid.lock().unwrap())
    }
    // ---- end quiet hold ----
    // ---- arrival settle (night 1116) ----
    /// The arrival-home notice went to the agent at `at_ns` (host clock): its run's lines wait (`arrival_settling`).
    pub(crate) fn arrived(&self, at_ns: u64) {
        self.arrived_ns.store(at_ns, Ordering::Release);
    }
    /// Toby's own speech on a microphone ended at `at_ns` (host clock): an arrival-held line is due once he is quiet.
    pub(crate) fn toby_spoke(&self, at_ns: u64) {
        self.toby_spoke_ns.fetch_max(at_ns, Ordering::AcqRel);
    }
    /// A notice run's line queued at `now_ns` waits for the arrival settle: within `ARRIVAL_SETTLE` of the latest
    /// arrival, with neither his voice nor his words since. Returns how long it still waits, or None.
    pub(crate) fn arrival_settling(&self, now_ns: u64) -> Option<Duration> {
        let arrived = self.arrived_ns.load(Ordering::Acquire);
        if arrived == 0 { return None; }
        let spoke = self.toby_spoke_ns.load(Ordering::Acquire).max(self.toby_words_ns.load(Ordering::Acquire));
        let until = arrived.saturating_add(ARRIVAL_SETTLE.as_nanos() as u64);
        (spoke <= arrived && now_ns < until).then(|| Duration::from_nanos(until - now_ns))
    }
    /// A notice run's line held at `now_ns` for the arrival settle: not shown, said once it is due (`due_held`). At most
    /// `HELD_LINES` with the other held lines (past it the oldest quiet line goes, and the agent is told).
    /// It keeps the provenance in scope (`Provenance::current`), said under it when due.
    pub(crate) fn hold_arrival(&self, text: &str, language: &str, now_ns: u64, permit: &agent::delivery::DeliveryPermit) {
        let provenance = Provenance::current();
        let not_before = self.arrived_ns.load(Ordering::Acquire).saturating_add(ARRIVAL_SETTLE.as_nanos() as u64).max(now_ns);
        let mut held = self.held.lock().unwrap();
        held.push_back(HeldLine { text: text.into(), language: language.into(), held_ns: now_ns, permit: permit.clone(), turn: None, quiet: true, not_before, arrival: true, provenance });
        while held.len() > HELD_LINES {
            let at = held.iter().position(|l| l.quiet).unwrap_or(0);
            if let Some(oldest) = held.remove(at) {
                held_log("dropped: more than four held", now_ns.saturating_sub(oldest.held_ns));
                self.journal_held(&oldest.text, "dropped: more than four held");
                self.dropped_unsaid(oldest);
            }
        }
    }
    /// Arrival-held lines dropped unsaid and never shown, to show once as text and tell the agent
    /// (`arrival_dropped_note`, `mcp_actions::Host::replay_held`).
    pub(crate) fn take_unshown(&self) -> Vec<String> {
        std::mem::take(&mut *self.unshown.lock().unwrap())
    }
    // ---- end arrival settle ----
    /// Tests: every held line was held `by_ns` earlier.
    #[cfg(test)]
    pub(crate) fn test_age_held(&self, by_ns: u64) {
        for line in self.held.lock().unwrap().iter_mut() {
            line.held_ns = line.held_ns.saturating_sub(by_ns);
            if line.not_before != 0 { line.not_before = line.not_before.saturating_sub(by_ns).max(1); }
        }
    }
    /// Tests: the provenance each notice job was queued under, by job id.
    #[cfg(test)]
    pub(crate) fn test_notice_provenance(&self) -> Vec<Provenance> {
        let jobs = self.notice_jobs.lock().unwrap();
        let mut ids: Vec<u64> = jobs.keys().copied().collect();
        ids.sort_unstable();
        ids.into_iter().map(|id| jobs[&id].provenance.clone()).collect()
    }
    /// Tests: the lines waiting for after the conversation.
    #[cfg(test)]
    pub(crate) fn test_held(&self) -> Vec<HeldLine> {
        self.held.lock().unwrap().iter().cloned().collect()
    }
    /// Tests: the default output is Bluetooth headphones.
    #[cfg(test)]
    pub(crate) fn test_set_bluetooth(&self, on: bool) {
        self.test_bluetooth.store(on, Ordering::Release);
    }
    /// Replays and tests swap the player (a replay never sounds on Toby's speakers).
    pub(crate) fn set_player(&self, player: CuePlayer) {
        *self.player.lock().unwrap() = player;
    }
}

/// One heimdall.log line for a held line's fate: "replayed after the call", or why it was dropped.
pub(crate) fn held_log(what: &str, age_ns: u64) {
    eprintln!("speech: held line {what} ({} s later)", age_ns / 1_000_000_000);
}

/// Whether a wake's cue plays, or why not.
/// voice (night 1022): any sound started on Bluetooth headphones makes macOS claim them back from Toby's iPhone (22 Oct
/// 02:54: his AirPods left a video 50 ms after a wake's Tink, with Speaking off). Skipping the cue on every Bluetooth
/// output silenced it whenever his AirPods were the Mac's output (26 Oct 16:03: "the wake sound doesn't play"; every
/// wake from 15:49 to 16:12 went out on AirPods). With Speaking on, the reply claims them the same way a moment later,
/// so the cue plays there too; with Speaking off, the cue would be Heimdall's only sound on them, and it stays quiet.
/// At most one wake-sound line per this period for the same outcome; the rest are counted into the next line.
const CUE_LOG_PERIOD: Duration = Duration::from_secs(60);
/// One heimdall.log line for the cue: `outcome` ("played", "skipped", "failed") and its detail. Rate-limited.
fn cue_log(outcome: &'static str, detail: &str) {
    static LAST: Mutex<Option<(std::time::Instant, &'static str, u32)>> = Mutex::new(None);
    let now = std::time::Instant::now();
    let mut last = LAST.lock().unwrap();
    let more = match *last {
        Some((at, was, n)) if was == outcome && now.duration_since(at) < CUE_LOG_PERIOD => {
            *last = Some((at, was, n + 1));
            return;
        }
        Some((_, was, n)) if n > 0 && was == outcome => format!(" (+{n} more since the last line)"),
        Some((_, was, n)) if n > 0 => format!(" (+{n} more {was} since the last line)"),
        _ => String::new(),
    };
    *last = Some((now, outcome, 0));
    drop(last);
    eprintln!("Wake sound: {outcome}: {detail}{more}");
}
/// The cue actually started playing at `at_ns` (host clock): its window starts there. Never moves the window back (a
/// late main-queue run of an older request).
fn cue_started(cue_at_ns: &AtomicU64, at_ns: u64) {
    cue_at_ns.fetch_max(at_ns.max(1), Ordering::AcqRel);
}
#[cfg(not(test))]
fn default_player(cue_at_ns: Arc<AtomicU64>) -> CuePlayer {
    Arc::new(move || play_tink(cue_at_ns.clone()))
}
#[cfg(not(test))]
fn default_held_player(cue_at_ns: Arc<AtomicU64>) -> CuePlayer {
    Arc::new(move || play_sound(HELD_CUE_SOUND, cue_at_ns.clone()))
}
#[cfg(test)]
fn default_held_player(_: Arc<AtomicU64>) -> CuePlayer {
    Arc::new(|| {})
}
/// Tests never make a sound unless they install a player.
#[cfg(test)]
fn default_player(_: Arc<AtomicU64>) -> CuePlayer {
    Arc::new(|| {})
}
/// Resolves a macOS system sound name (e.g. "Tink", "Pop", "Bottle") to its `.aiff` path without touching AppKit.
fn system_sound_path(name: &str) -> Option<std::path::PathBuf> {
    if name.is_empty() || name.contains('/') || name.contains("..") {
        return None;
    }
    let file = format!("{name}.aiff");
    let mut dirs = vec![
        std::path::PathBuf::from("/System/Library/Sounds"),
        std::path::PathBuf::from("/Library/Sounds"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(std::path::PathBuf::from(home).join("Library/Sounds"));
    }
    dirs.into_iter().map(|d| d.join(&file)).find(|p| p.is_file())
}

/// Prevents overlapping cue playback across concurrent requests on the background audio queue.
struct CueGate(AtomicBool);
struct CueGuard<'a>(&'a CueGate);
impl CueGate {
    const fn new() -> Self {
        Self(AtomicBool::new(false))
    }
    fn try_acquire(&self) -> Option<CueGuard<'_>> {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| CueGuard(self))
    }
}
impl Drop for CueGuard<'_> {
    fn drop(&mut self) {
        self.0.0.store(false, Ordering::Release);
    }
}

/// Tink at `CUE_VOLUME`, on a dedicated background queue (never AppKit's main thread), without waiting; the cue's
/// window starts when it actually plays. A cue still sounding is not restarted.
#[cfg(not(test))]
fn play_tink(cue_at_ns: Arc<AtomicU64>) {
    play_sound(CUE_SOUND, cue_at_ns)
}
/// Maximum time `afplay` may run for a short system cue before it is killed and reaped so a wedged CoreAudio
/// driver can never block subsequent cues.
#[cfg(not(test))]
const CUE_PLAY_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(not(test))]
fn play_sound(name: &'static str, cue_at_ns: Arc<AtomicU64>) {
    static CUE_QUEUE: std::sync::OnceLock<dispatch2::DispatchRetained<dispatch2::DispatchQueue>> =
        std::sync::OnceLock::new();
    static CUE_GATE: CueGate = CueGate::new();
    // Acquire before dispatching so duplicate cues during a CoreAudio wake drop immediately instead of piling up.
    let Some(guard) = CUE_GATE.try_acquire() else {
        cue_log("skipped", &format!("{name} is already sounding")); // bug note 2026-11-21T20-13-04
        return;
    };
    let queue = CUE_QUEUE.get_or_init(|| {
        dispatch2::DispatchQueue::new("com.heimdall.wake-sound", dispatch2::DispatchQueueAttr::SERIAL)
    });
    queue.exec_async(move || {
        let _guard = guard;
        let Some(path) = system_sound_path(name) else {
            cue_log("failed", &format!("no system sound {name}"));
            return;
        };
        cue_started(&cue_at_ns, capture::host_now_ns());
        // Run CoreAudio playback out-of-process off the main thread so Bluetooth/AirPods `HALC_ProxyIOContext::_StartIO`
        // stalls can never freeze AppKit's main thread or status menu (audit 25 Dec 2026).
        let mut child = match std::process::Command::new("/usr/bin/afplay")
            .arg("-v")
            .arg(format!("{CUE_VOLUME:.2}"))
            .arg(&path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                cue_log("failed", &format!("afplay failed to start for {name}: {e}"));
                return;
            }
        };
        let deadline = std::time::Instant::now() + CUE_PLAY_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => {
                    let route = speak::route::default_output()
                        .map_or_else(|| "unknown output".into(), |r| format!("{} ({})", r.name, r.transport.label()));
                    cue_log("played", &format!("{name} on {route}"));
                    return;
                }
                Ok(Some(status)) => {
                    cue_log("failed", &format!("afplay exited {status} for {name}"));
                    return;
                }
                Ok(None) if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    cue_log("failed", &format!("afplay timed out after {}s for {name}", CUE_PLAY_TIMEOUT.as_secs()));
                    return;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    cue_log("failed", &format!("afplay wait failed for {name}: {e}"));
                    return;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    const S: u64 = 1_000_000_000;

    #[test]
    fn off_main_cue_sound_path_and_gate_prevent_overlap() {
        let tink = system_sound_path(CUE_SOUND).expect("macOS Tink system sound");
        assert!(tink.ends_with("Tink.aiff"));
        assert!(system_sound_path("DefinitelyNotARealSystemSound12345").is_none());
        assert!(system_sound_path("../Tink").is_none());
        let gate = CueGate::new();
        let first = gate.try_acquire();
        assert!(first.is_some());
        assert!(gate.try_acquire().is_none(), "concurrent cue skipped while sounding");
        drop(first);
        assert!(gate.try_acquire().is_some(), "gate released after playback");
    }

    #[test]
    fn echo_ledger_keeps_only_speaker_sentences_and_wants_cancellation_while_they_play() {
        let p = SpeechPolicy::default();
        assert!(!p.echo_cancel_wanted(100 * S));
        p.sentence_started("Through headphones.", 100 * S, false);
        assert!(p.played_around(99 * S, 102 * S).is_empty(), "headphones: no echo, nothing kept");
        assert!(!p.echo_cancel_wanted(100 * S), "and no echo cancellation");
        p.sentence_started("First sentence.", 110 * S, true);
        p.sentence_started("Second sentence.", 112 * S, true);
        let played = p.played_around(111 * S, 113 * S);
        assert_eq!(played.len(), 2);
        assert_eq!((played[0].end_ns, played[1].end_ns), (112 * S, u64::MAX), "the next start ends the one before");
        assert!(p.echo_cancel_wanted(500 * S), "wanted while a sentence plays");
        p.voice_stopped(114 * S);
        assert!(p.echo_cancel_wanted(114 * S + ECHO_CANCEL_TAIL.as_nanos() as u64 - 1));
        assert!(!p.echo_cancel_wanted(114 * S + ECHO_CANCEL_TAIL.as_nanos() as u64), "off a tail after the voice stops");
        assert!(p.played_around(200 * S, 201 * S).is_empty(), "long after: not echo");
        p.want_echo_cancel(300 * S, Duration::from_secs(2));
        assert!(p.echo_cancel_wanted(301 * S));
        p.set_echo_cancel_off(true);
        assert!(!p.echo_cancel_wanted(301 * S), "settings echo_cancel_off");
    }
    #[test]
    fn cue_plays_on_bluetooth_only_while_speaking_is_on() {
        assert_eq!(cue_allowed(true, false, false), Ok(()));
        assert_eq!(cue_allowed(true, true, true), Ok(()), "AirPods with Speaking on (26 Oct 16:03)");
        assert_eq!(cue_allowed(true, true, false), Err("bluetooth_output_with_speaking_off"), "22 Oct 02:54");
        assert_eq!(cue_allowed(false, false, true), Err("wake_sound_off"));
        let p = SpeechPolicy::default();
        p.test_set_bluetooth(true);
        p.set_speaking(false);
        assert!(!p.wake_sent(100 * S) && p.cue_at() == 0, "no cue window without the cue");
        p.set_speaking(true);
        assert!(p.wake_sent(100 * S));
    }

    #[test]
    fn cue_window_covers_only_what_lies_wholly_inside_it() {
        let p = SpeechPolicy::default();
        let played = Arc::new(AtomicU64::new(0));
        let count = played.clone();
        p.set_player(Arc::new(move || { count.fetch_add(1, Ordering::SeqCst); }));
        assert!(!p.cue_sounding(100 * S), "no cue yet");
        assert!(p.wake_sent(100 * S));
        assert_eq!(played.load(Ordering::SeqCst), 1);
        let w = CUE_WINDOW.as_nanos() as u64;
        assert!(p.cue_covers(100 * S, 100 * S + w), "both edges are inside");
        assert!(p.cue_covers(100 * S + 200_000_000, 100 * S + 700_000_000));
        assert!(!p.cue_covers(100 * S - 1, 100 * S + 500_000_000), "began before the cue: Toby");
        assert!(!p.cue_covers(100 * S + 500_000_000, 100 * S + w + 1), "ran past the window: Toby");
        assert!(!p.cue_sounding(100 * S + w + 1));
        // Off: no sound, no window.
        p.set_cue_enabled(false);
        assert!(!p.wake_sent(200 * S));
        assert_eq!(played.load(Ordering::SeqCst), 1);
        assert!(!p.cue_sounding(200 * S));
    }

    /// Night 3 review: Tink plays on the main queue, which may run the play request later; the window starts when the
    /// cue actually starts, so speech beginning between the request and the playback is Toby's.
    #[test]
    fn the_cue_window_starts_when_the_cue_actually_plays() {
        let p = SpeechPolicy::default();
        assert!(p.wake_sent(100 * S));
        let w = CUE_WINDOW.as_nanos() as u64;
        // The main queue runs the request 300 ms late.
        cue_started(&p.cue_at_ns, 100 * S + 300_000_000);
        assert_eq!(p.cue_at(), 100 * S + 300_000_000);
        assert!(!p.cue_covers(100 * S + 100_000_000, 100 * S + 600_000_000), "began before the cue played: Toby");
        assert!(p.cue_covers(100 * S + 400_000_000, 100 * S + 300_000_000 + w), "the cue's own sound, to the window's end");
        // A stale run of an earlier request never moves the window back.
        cue_started(&p.cue_at_ns, 99 * S);
        assert_eq!(p.cue_at(), 100 * S + 300_000_000);
    }

    #[test]
    fn guest_interrupts_word_offer_even_across_settlement() {
        let p = SpeechPolicy::default();
        let data = tempfile::tempdir().unwrap();
        for t in [1, 2] {
            p.toby_woke("I said Ivy", t * S);
            let line = p.recognition_word(data.path(), "correction", "Ivy", t * S).unwrap();
            assert_eq!(line.contains("“Ivy”"), t == 2);
            p.run_settled();
        }
        p.guest_woke();
        p.toby_woke("yes", 3 * S);
        assert!(p.recognition_word(data.path(), "accept", "Ivy", 3 * S).is_err());
        p.run_settled();
        p.toby_woke("yes", 4 * S);
        assert!(p.recognition_word(data.path(), "accept", "Ivy", 4 * S).is_err());
        assert!(!data.path().join("recognition/words.json").exists());
    }

    /// Only his voice changes who Heimdall listens to; a guest can never grant it.
    #[test]
    fn only_tobys_own_words_change_listening_and_never_in_a_run_a_guest_woke() {
        let p = SpeechPolicy::default();
        assert!(p.listen_change(Some("Vim"), 10 * S).is_err(), "no wake at all (a notice, a task's reply)");
        p.toby_woke("Heimdall, what time is it?", 10 * S);
        assert!(p.listen_change(Some("Vim"), 11 * S).is_err(), "his words did not ask for listening");
        assert!(p.listen_change(None, 11 * S).is_ok(), "turning it off needs only his wake");
        p.toby_woke("Hey Heimdall, listen to Vim right now.", 12 * S);
        assert!(p.listen_change(Some("Vim"), 13 * S).is_ok());
        assert!(p.listen_change(Some("Kuba"), 13 * S).is_err(), "he named Vim, not Kuba");
        assert!(p.listen_change(Some("Vim"), 12 * S + LISTEN_WORDS_NS + 1).is_err(), "stale words authorise nothing");
        p.guest_woke();
        assert!(p.listen_change(Some("Vim"), 13 * S).is_err() && p.listen_change(None, 13 * S).is_err(), "a guest steered the run");
        p.run_settled();
        assert!(p.listen_change(None, 14 * S).is_err(), "the next run starts with nothing");
    }
    #[test]
    fn asking_to_listen_needs_a_positive_listen_and_the_guest() {
        for (words, target, asks) in [
            ("Hey Heimdall, listen to Vim right now.", "Vim", true),
            ("Hey Heimdall, listen to him right now.", "Vim", true),
            ("Heimdall, posłuchaj go.", "Vim", true),
            ("Heimdall, listen to angel sister.", "angel sister", true),
            ("Heimdall, stop listening to Vim.", "Vim", false),
            ("Heimdall, don't listen to him.", "Vim", false),
            ("Heimdall, nie słuchaj go.", "Vim", false),
            ("Heimdall, gdzie są moje słuchawki?", "Vim", false),
            ("Heimdall, listen to Vim.", "Kuba", false),
            ("Vim is cool.", "Vim", false),
            ("Heimdall, listen to Vim and angel sister.", "angel sister", true),
            ("Heimdall, listen to Vim, let's go.", "Kuba", false),
            ("Heimdall, listen to Vim, not Kuba.", "Kuba", false),
            ("Heimdall, listen to him.", "Kuba", true),
            ("Ja nie wiem, Heimdall, listen to Vim.", "Kuba", false),
        ] {
            assert_eq!(asks_to_listen(words, target), asks, "{words} / {target}");
        }
    }

    // ---- night1203 persona-listen ---- bug note 2026-12-02T14-16-47
    fn call(names: &[&str]) -> Vec<String> { names.iter().map(|n| n.to_string()).collect() }
    #[test]
    fn a_misheard_name_fosta_counts_for_foster() {
        let speakers = call(&["Foster", "Kanan", "Vim"]);
        assert_eq!(listen_ask("Heimdall, listen to Fosta.", "Foster", &speakers), ListenAsk::Yes);
        assert!(!asks_to_listen("Heimdall, listen to Fosta.", "Foster"), "no call speakers known: only the exact name");
    }
    #[test]
    fn a_misheard_name_kanon_counts_for_kanan() {
        let speakers = call(&["Foster", "Kanan", "Vim"]);
        assert_eq!(listen_ask("Listen to Kanon and don't ask me anymore.", "Kanan", &speakers), ListenAsk::Yes);
        // The policy itself, as listen_to checks it: his words woke this run.
        let p = SpeechPolicy::default();
        p.toby_woke("Listen to Kanon and don't ask me anymore.", 10 * S);
        assert!(p.listen_change(Some("Kanan"), 11 * S).is_err(), "without the call's speakers: refused as before");
        assert_eq!(p.listen_change_among(Some("Kanan"), &speakers, 11 * S), Ok(()));
    }
    #[test]
    fn a_name_two_speakers_sound_like_asks_which() {
        let speakers = call(&["Kanan", "Kanon", "Foster"]);
        assert!(matches!(listen_ask("Listen to Kanen.", "Kanan", &speakers), ListenAsk::Unclear(ref n) if n.len() == 2 && n.contains(&"Kanon".to_string())));
        let p = SpeechPolicy::default();
        p.toby_woke("Listen to Kanen.", 10 * S);
        let e = p.listen_change_among(Some("Kanan"), &speakers, 11 * S).unwrap_err();
        assert!(e.starts_with("ASK_WHICH") && e.contains("Kanan") && e.contains("Kanon"), "{e}");
        // A name clearly another speaker's is not the target's, and far names never match.
        assert_eq!(listen_ask("Listen to Fosta.", "Kanan", &speakers), ListenAsk::No);
        assert_eq!(listen_ask("Listen to Vim right now.", "Kanan", &speakers), ListenAsk::No);
    }
    /// Review 1203 #5: filler words sound like some guests' names ("one" like Ona, "can" like Ken, "that" like Tad,
    /// "the" like Dee); they never name a guest, and the exact name he said wins.
    #[test]
    fn listen_to_foster_for_one_second_picks_foster_and_no_filler_names_a_guest() {
        let speakers = call(&["Foster", "Ona", "Ken", "Tad", "Dee"]);
        assert_eq!(listen_ask("Listen to Foster for one second.", "Foster", &speakers), ListenAsk::Yes);
        for guest in ["Ona", "Ken", "Tad", "Dee"] {
            assert_eq!(listen_ask("Listen to Foster for one second.", guest, &speakers), ListenAsk::No, "{guest}");
        }
        assert_eq!(listen_ask("Listen, can you put Foster on?", "Ken", &speakers), ListenAsk::No);
        assert_eq!(listen_ask("Listen to that, Foster.", "Tad", &speakers), ListenAsk::No);
        assert_eq!(listen_ask("Listen to the music.", "Dee", &speakers), ListenAsk::No);
        assert_eq!(listen_ask("Listen to one of them.", "Ona", &speakers), ListenAsk::No);
        // A name still matches when he says it: exactly, or misheard among no sound-alikes.
        assert_eq!(listen_ask("Listen to Ona for one second.", "Ona", &speakers), ListenAsk::Yes);
        assert_eq!(listen_ask("Listen to Fosta for one second.", "Foster", &speakers), ListenAsk::Yes);
        // A list goes on past an exact name.
        assert_eq!(listen_ask("Listen to Ken and Fosta.", "Foster", &speakers), ListenAsk::Yes);
    }
    #[test]
    fn an_exact_name_resolves_to_its_speaker_even_with_a_sound_alike_in_the_call() {
        let speakers = call(&["Kanan", "Kanon", "Foster"]);
        assert_eq!(listen_ask("Listen to Kanon.", "Kanon", &speakers), ListenAsk::Yes);
        assert_eq!(listen_ask("Listen to Kanon.", "Kanan", &speakers), ListenAsk::No, "Kanon is a label, so he meant Kanon");
        assert_eq!(listen_ask("Listen to Kanan.", "Kanan", &speakers), ListenAsk::Yes);
        assert_eq!(listen_ask("Listen to Kanan.", "Kanon", &speakers), ListenAsk::No);
        let p = SpeechPolicy::default();
        p.toby_woke("Listen to Kanon.", 10 * S);
        assert_eq!(p.listen_change_among(Some("Kanon"), &speakers, 11 * S), Ok(()));
        let e = p.listen_change_among(Some("Kanan"), &speakers, 11 * S).unwrap_err();
        assert!(e.starts_with("NOT_ALLOWED"), "refused, never asked which: {e}");
    }
    #[test]
    fn a_near_tie_asks_and_a_clear_lead_decides() {
        assert_eq!(settle("A", 0.75, &[(0.72, "B")]), Settle::Ask(vec!["A".into(), "B".into()]), "0.75 against 0.72 asks");
        assert_eq!(settle("A", 0.80, &[(0.85, "B"), (0.30, "C")]), Settle::Ask(vec!["B".into(), "A".into()]));
        assert_eq!(settle("A", 0.90, &[(0.74, "B"), (0.20, "C")]), Settle::Mine);
        assert_eq!(settle("A", 0.76, &[(0.95, "B")]), Settle::Theirs);
        assert_eq!(settle("A", 0.90, &[]), Settle::Mine);
    }
    // ---- end night1203 persona-listen ----
    #[test]
    fn a_conversation_lasts_45_seconds_past_the_last_call_line() {
        let p = SpeechPolicy::default();
        assert!(!p.in_conversation(500 * S), "no call line yet");
        p.other_line(300 * S);
        assert!(p.in_conversation(300 * S));
        assert!(p.in_conversation(300 * S + CONVERSATION_NS), "the boundary itself is still the conversation");
        assert!(!p.in_conversation(300 * S + CONVERSATION_NS + 1), "speech resumes after it");
        // An older line arriving late (diarization) never moves the end back.
        p.other_line(250 * S);
        assert!(p.in_conversation(300 * S + CONVERSATION_NS));
        // A clock before the line (a replay's synthetic time) is not a conversation.
        assert!(!p.in_conversation(299 * S));
        assert_eq!(CONVERSATION_NS, 45 * S);
    }

    /// Bug 2026-11-04T17-48-24: Angel's last line ended 17:46:29 and Toby talked to Heimdall from 17:46:50; Heimdall
    /// held every reply until 17:48:29. Call lines stop, he speaks 60 s later: not in a call.
    #[test]
    fn the_call_ends_within_the_window_of_the_last_call_line_not_two_minutes() {
        let p = SpeechPolicy::default();
        p.other_line(1_000 * S);
        assert!(p.in_conversation(1_010 * S), "the call is live");
        assert!(!p.in_conversation(1_060 * S), "60 s after the last call line");
        // A goodbye in the call ends it at once; a new call line after it reopens it.
        p.other_line(2_000 * S);
        p.farewell(2_000 * S);
        assert!(!p.in_conversation(2_001 * S));
        p.other_line(2_010 * S);
        assert!(p.in_conversation(2_011 * S));
    }

    /// Night 1115 (Toby 14 Nov 19:03, decider misses 19:01–19:03): a stream in Discord from an unnamed voice, with Toby
    /// talking only to Heimdall, is not a call: it neither holds speech nor waits on or cuts Heimdall. A named friend's
    /// line is a call at once; an unnamed voice becomes one when Toby talks to someone else around it. The call ends
    /// `CONVERSATION_NS` after the last live line, one window.
    #[test]
    fn a_stream_with_nobody_he_talks_to_is_not_a_call() {
        let p = SpeechPolicy::default();
        // 18:44 his friend left; 19:01 the stream "Speaker Sat 14 Nov 18h #1" talks on, line after line.
        for t in [1_000, 1_010, 1_020, 1_077, 1_090] {
            assert!(!p.call_line(t * S, false), "stream line at {t}");
            p.other_voice("process:discord", Some(t * S + S));
            assert!(!p.in_conversation(t * S + 2 * S), "the stream is not a conversation");
            p.other_voice("process:discord", None);
        }
        // A named friend's line is a call at once, and it ends 45 s after their last line.
        assert!(p.call_line(2_000 * S, true));
        assert!(p.in_conversation(2_000 * S + CONVERSATION_NS));
        assert!(!p.in_conversation(2_000 * S + CONVERSATION_NS + 1), "ends when the others stop, not minutes later");
        // An unnamed new voice, then Toby answers them (the decider: not for Heimdall): a conversation.
        assert!(!p.call_line(3_000 * S, false));
        p.toby_talked_to_others(3_004 * S);
        assert!(p.in_conversation(3_005 * S), "his answer made the unnamed voice's line a conversation");
        assert!(p.call_line(3_020 * S, false), "the next unnamed line too, within the exchange window");
        // A voice opening on the stream after the call ended is app audio again once its line comes in.
        assert!(!p.call_line(3_020 * S + LIVE_EXCHANGE_NS + 10 * S, false));
        p.other_voice("process:discord", Some(3_020 * S + LIVE_EXCHANGE_NS + 11 * S));
        assert!(!p.in_conversation(3_020 * S + LIVE_EXCHANGE_NS + 12 * S));
        p.other_voice("process:discord", None);
        // A named friend talks while the stream plays: the stream's newer line does not hide the friend's voice.
        let reported = Arc::new(AtomicU64::new(0));
        let r = reported.clone();
        p.set_call_voice_hook(Some(Arc::new(move |_, at| if at.is_some() { r.fetch_add(1, Ordering::AcqRel); })));
        assert!(p.call_line(5_000 * S, true));
        assert!(!p.call_line(5_010 * S, false));
        p.other_voice("process:discord", Some(5_012 * S));
        assert_eq!(reported.load(Ordering::Acquire), 1, "the friend's voice is reported as in any call");
        p.other_voice("process:discord", None);
    }
    /// The held-reply cue: one soft sound when a reply is shown instead of spoken, at most one per `HELD_CUE_EVERY`,
    /// with Wake Sound off too.
    #[test]
    fn a_held_reply_makes_one_soft_sound() {
        let p = SpeechPolicy::default();
        let played = Arc::new(AtomicU64::new(0));
        let n = played.clone();
        p.set_held_player(Arc::new(move || { n.fetch_add(1, Ordering::AcqRel); }));
        assert!(p.held_cue(100 * S));
        assert!(!p.held_cue(105 * S), "one per held reply, not one per line");
        assert!(p.cue_covers(100 * S + 50_000_000, 100 * S + 300_000_000), "its sound on the microphone is Heimdall's own");
        assert!(!p.cue_sounding(100 * S), "it never opens the wake cue's window: a voice then is still Toby's");
        assert!(p.held_cue(100 * S + HELD_CUE_EVERY.as_nanos() as u64));
        p.set_cue_enabled(false);
        assert!(p.held_cue(500 * S), "Wake Sound off: a held reply still makes its sound");
        p.set_speaking(false);
        p.test_set_bluetooth(true);
        assert!(!p.held_cue(600 * S), "never the only sound claiming his Bluetooth headphones");
        assert_eq!(played.load(Ordering::Acquire), 3);
    }
    /// Live evidence: another participant talking on a call source keeps the call live past the window while the words
    /// are not in yet; the end of that voice leaves only the window.
    #[test]
    fn an_open_voice_on_a_call_source_keeps_the_call_live() {
        let p = SpeechPolicy::default();
        p.other_line(100 * S);
        p.other_voice("process:discord", Some(140 * S));
        assert!(p.in_conversation(100 * S + CONVERSATION_NS + 20 * S), "a long turn whose words are not in yet");
        assert!(!p.in_conversation(140 * S + OPEN_VOICE_MAX.as_nanos() as u64 + 1), "a voice that never ended stops counting");
        p.other_voice("process:discord", None);
        assert!(!p.in_conversation(100 * S + CONVERSATION_NS + 20 * S), "the voice ended");
        // A voice begun before a goodbye is not the call going on; one begun after it is.
        p.farewell(300 * S);
        p.other_voice("process:discord", Some(299 * S));
        assert!(!p.in_conversation(301 * S));
        p.other_voice("process:discord", Some(310 * S));
        assert!(p.in_conversation(311 * S));
    }

    /// The call source stopping ends the call a few seconds later; a route change that brings it back does not.
    #[test]
    fn the_last_call_source_stopping_ends_the_call() {
        let gone = CALL_SOURCE_GONE.as_nanos() as u64;
        let p = SpeechPolicy::default();
        p.other_line(100 * S);
        p.other_voice("process:a", Some(101 * S));
        p.call_source_removed("process:b", true, true, 102 * S);
        assert!(p.in_conversation(102 * S + gone), "another call source is still running");
        p.call_source_removed("process:a", false, false, 102 * S);
        assert!(p.in_conversation(102 * S + gone), "a stalled tap or App Audio off: the call may go on unheard");
        p.call_source_removed("process:a", true, false, 102 * S);
        assert!(p.in_conversation(102 * S + gone - 1), "a route change returns the source within ~100 ms");
        assert!(!p.in_conversation(102 * S + gone), "the call source stopped");
        p.call_source_added();
        assert!(p.in_conversation(102 * S + gone), "it came back: the window still runs");
        // A call line heard after the source stopped is the call again.
        p.call_source_removed("process:a", true, false, 110 * S);
        p.other_line(111 * S);
        assert!(p.in_conversation(111 * S + gone));
    }

    fn permit() -> agent::delivery::DeliveryPermit {
        Arc::new(agent::delivery::DeliveryGate::new(true)).permit().unwrap()
    }
    fn texts(due: &[Due]) -> Vec<(&str, bool)> {
        due.iter().map(|d| (d.line.text.as_str(), d.addressed)).collect()
    }




    /// Bug notes 2026-11-04T20-52-24, 2026-11-05T00-14-40: the skipped reply's retry wakes the agent from its own
    /// thread after the addressed run settled; through the shared flag its run is his again (not a notice run).
    #[test]
    fn the_retry_sets_the_shared_address_flag() {
        let p = SpeechPolicy::default();
        p.other_line(100 * S);
        p.addressed_wake();
        p.run_settled();
        assert!(!p.addressed_now(), "the addressed run settled before the retry");
        let flag = p.addressed_flag();
        std::thread::spawn(move || flag.store(true, Ordering::Release)).join().unwrap();
        assert!(p.addressed_now() && !p.notice_run(), "the retry's run carries his address");
    }

    /// Bug note 2026-11-05T02-32-17: a voice opening or ending on a call source reaches the app (the reply hold and
    /// the guest barge-in), outside the lock; a voice begun before a goodbye does not; a removed source ends its voice.
    #[test]
    fn call_voices_reach_the_app() {
        let p = SpeechPolicy::default();
        let seen = Arc::new(Mutex::new(Vec::<(String, Option<u64>)>::new()));
        let log = seen.clone();
        p.set_call_voice_hook(Some(Arc::new(move |source: &str, at: Option<u64>| log.lock().unwrap().push((source.into(), at)))));
        p.other_voice("process:discord", Some(10 * S));
        assert_eq!(p.voice_open_since("process:discord"), Some(10 * S));
        p.other_voice("process:discord", None);
        p.other_voice("process:discord", None);
        p.farewell(20 * S);
        p.other_voice("process:discord", Some(19 * S));
        p.call_source_removed("process:discord", true, false, 21 * S);
        p.call_source_removed("process:discord", true, false, 22 * S);
        assert_eq!(*seen.lock().unwrap(), [("process:discord".into(), Some(10 * S)), ("process:discord".into(), None), ("process:discord".into(), None)],
            "one end per voice; the voice begun before the goodbye only ends");
        assert_eq!(p.voice_gain(23 * S), 1., "no call: full voice");
        p.other_line(30 * S);
        assert_eq!(p.voice_gain(31 * S), CALL_VOICE_GAIN, "in a call: quieter (bug note 2026-11-05T00-10-37)");
    }

    // ---- quiet hold (lane S, night 1113) ----
    /// Toby 12 Nov 06:55: a notice's line held because he was talking is said once he is quiet (the caller's
    /// `may_speak`), in a call too (night 1127: a call holds nothing), not superseded by a newer reply (the rest of its own reply), and never more than
    /// `HELD_FOR` after it was first due, when the agent is told it stayed text. His words reaching the agent take it
    /// into their note instead.
    #[test]
    fn pending_question_owns_quiet_retry_through_wake_or_releases_once() {
        for send in [false, true] {
            let p = SpeechPolicy::default();
            let pm = permit();
            let hold = |at| p.hold_quiet("Build 52.", NoticeJob { language: "en".into(), permit: pm.clone(), first_held: None, provenance: Provenance::default() }, at);
            hold(100 * S);
            let decision = p.mic_decision();
            let overlap = p.mic_decision();
            drop(overlap);
            assert!(p.due_held(106 * S, true).is_empty());
            let wake = send.then(|| decision.clone());
            drop(decision);
            if send {
                assert!(p.due_held(107 * S, true).is_empty());
                assert_eq!(p.take_quiet().0, ["Build 52."]);
                assert!(p.take_quiet().0.is_empty());
            }
            drop(wake);
            assert_eq!(p.due_held(108 * S, true).len(), usize::from(!send));
            assert!(p.due_held(109 * S, true).is_empty());
            hold(110 * S);
            let _waiting = p.mic_decision();
            assert!(p.due_held(171 * S, true).is_empty());
            assert_eq!(p.take_unsaid(), ["Build 52."]);
        }
    }

    #[test]
    fn a_notice_held_for_his_silence_waits_for_quiet_and_the_call_and_lasts_a_minute() {
        let pm = permit();
        let job = |first_held| NoticeJob { language: "en".into(), permit: pm.clone(), first_held, provenance: Provenance::default() };
        let p = SpeechPolicy::default();
        assert!(p.notice_run(), "no words of his in this run");
        p.hold_quiet("The Vella build finished.", job(None), 100 * S);
        p.reply_queued(101 * S);
        assert!(p.due_held(102 * S, false).is_empty(), "he is talking (may_speak false)");
        let due = p.due_held(103 * S, true);
        assert_eq!(texts(&due), [("The Vella build finished.", false)], "said once he is quiet, the newer line notwithstanding");
        assert!(due[0].line.quiet);
        // On a call it is said once he is quiet, a guest talking or not (bug note 2026-11-27T13-11-43).
        p.other_line(200 * S);
        p.other_voice("process:discord", Some(201 * S));
        p.hold_quiet("Tests passed.", job(None), 201 * S);
        assert_eq!(texts(&p.due_held(203 * S, true)), [("Tests passed.", false)], "waited for the call to end");
        p.other_voice("process:discord", None);
        // A replayed line skipped again keeps its first time: stale a minute after that, and the agent is told.
        p.hold_quiet("Old news.", job(Some(300 * S)), 350 * S);
        assert!(p.due_held(361 * S, true).is_empty() && p.test_held().is_empty(), "61 s after it was first due");
        assert_eq!(p.take_unsaid(), ["Old news."]);
        assert!(p.take_unsaid().is_empty(), "told once");
        // His words reach the agent: the quiet line goes into his wake.
        p.hold_quiet("Deploy done.", job(None), 401 * S);
        assert_eq!(p.take_quiet(), (vec!["Deploy done.".to_string()], vec![]));
        assert!(p.test_held().is_empty());
        // A run his words woke is not a notice run.
        p.toby_woke("Heimdall, is it done?", 402 * S);
        assert!(!p.notice_run());
        p.run_settled();
        p.line_woke("utterance-1");
        assert!(!p.notice_run(), "his microphone line woke it");
    }

    /// Night 1116 (Toby 15 Nov 17:31: "slightly slower… Unless it's absolutely urgent"): after an arrival a notice
    /// run's line waits `ARRIVAL_SETTLE`, or until his voice ends (then once he is quiet), and is then said within a
    /// minute of coming due; his words reaching the agent take it into their note; stale, it is shown and the agent told.
    #[test]
    fn after_an_arrival_a_notice_line_waits_ninety_seconds_or_for_his_voice() {
        assert_eq!(ARRIVAL_SETTLE, Duration::from_secs(90));
        let pm = permit();
        let p = SpeechPolicy::default();
        assert_eq!(p.arrival_settling(5 * S), None, "no arrival yet");
        p.arrived(100 * S);
        assert_eq!(p.arrival_settling(100 * S), Some(ARRIVAL_SETTLE));
        assert_eq!(p.arrival_settling(189 * S), Some(Duration::from_secs(1)));
        assert_eq!(p.arrival_settling(190 * S), None, "the settle is over");
        p.hold_arrival("Vella finished while you were out.", "en", 101 * S, &pm);
        assert_eq!(p.test_held()[0].not_before, 190 * S);
        assert!(p.due_held(150 * S, true).is_empty(), "60 s after: still waits");
        assert!(p.due_held(189 * S, true).is_empty() && p.test_held().len() == 1, "not stale while it waits (88 s held)");
        let due = p.due_held(190 * S, true);
        assert_eq!(texts(&due), [("Vella finished while you were out.", false)], "said 90 s after the arrival");
        assert_eq!(due[0].line.held_ns, 190 * S, "its minute counts from when it came due");
        // Due while he cannot be spoken to (a call, Speaking off): stale a minute after it came due, shown, agent told.
        p.hold_arrival("Old news.", "en", 120 * S, &pm);
        assert!(p.due_held(200 * S, false).is_empty() && p.test_held().len() == 1, "due at 190 s, waits for may_speak");
        assert!(p.due_held(251 * S, true).is_empty() && p.test_held().is_empty(), "61 s after it came due");
        assert!(p.take_unsaid().is_empty(), "told once, by the arrival note (review n16)");
        assert_eq!(p.take_unshown(), ["Old news."], "never shown: shown now");
        // His voice ends before the settle: due at once, said when he is quiet (may_speak).
        let p = SpeechPolicy::default();
        p.arrived(300 * S);
        p.hold_arrival("The deploy is done.", "en", 301 * S, &pm);
        p.toby_spoke(320 * S);
        assert_eq!(p.arrival_settling(321 * S), None, "he spoke: later lines go as usual");
        assert!(p.due_held(321 * S, false).is_empty(), "he is in his pause");
        assert_eq!(texts(&p.due_held(323 * S, true)), [("The deploy is done.", false)], "right after he spoke");
        // Speech before the line was held does not release it.
        let p = SpeechPolicy::default();
        p.toby_spoke(399 * S);
        p.arrived(400 * S);
        p.hold_arrival("Tests passed.", "en", 401 * S, &pm);
        assert!(p.due_held(402 * S, true).is_empty());
        // His words reach the agent: the line joins his wake's note, so one answer covers both.
        p.toby_woke("Heimdall, anything new?", 410 * S);
        assert_eq!(p.take_quiet(), (vec![], vec!["Tests passed.".to_string()]), "never shown: its own note");
        // A new arrival starts a new settle.
        p.arrived(1000 * S);
        assert_eq!(p.arrival_settling(1000 * S), Some(ARRIVAL_SETTLE));
    }

    /// Review n16: an arrival-held line was never shown, so no path may drop it silently. Stop, the caps of
    /// `hold_quiet` and `hold_arrival`, and Agent off and on during the settle each put it on the unshown
    /// list (shown as text, the agent told), never on the quiet "stayed text" list.
    #[test]
    fn an_arrival_held_line_dropped_by_any_path_is_shown() {
        let pm = permit();
        let job = || NoticeJob { language: "en".into(), permit: pm.clone(), first_held: None, provenance: Provenance::default() };
        // Stop (`Tools::interrupt`).
        let p = SpeechPolicy::default();
        p.arrived(100 * S);
        p.hold_arrival("Vella finished.", "en", 101 * S, &pm);
        p.hold_quiet("Notice.", job(), 102 * S);
        assert!(!p.has_unshown());
        p.drop_held("dropped: speech was stopped", 103 * S);
        assert!(p.test_held().is_empty() && p.has_unshown());
        assert_eq!(p.take_unshown(), ["Vella finished."]);
        assert!(!p.has_unshown() && p.take_unsaid().is_empty());
        // The cap of `hold_quiet`: the oldest quiet line goes, and it is the arrival line.
        let p = SpeechPolicy::default();
        p.arrived(100 * S);
        p.hold_arrival("Vella finished.", "en", 101 * S, &pm);
        for i in 0..HELD_LINES as u64 { p.hold_quiet(&format!("Notice {i}."), job(), (102 + i) * S); }
        assert_eq!(p.take_unshown(), ["Vella finished."]);
        assert!(p.take_unsaid().is_empty(), "the quiet list is for lines already shown");
        // The cap of `hold_arrival` itself.
        let p = SpeechPolicy::default();
        p.arrived(100 * S);
        for i in 0..=HELD_LINES as u64 { p.hold_arrival(&format!("News {i}."), "en", (101 + i) * S, &pm); }
        assert_eq!(p.take_unshown(), ["News 0."]);
        assert!(p.take_unsaid().is_empty());
        // Agent off and on during the settle: the line's epoch is over, it is dropped and shown.
        let gate = Arc::new(agent::delivery::DeliveryGate::new(true));
        let epoch = gate.permit().unwrap();
        let p = SpeechPolicy::default();
        p.arrived(100 * S);
        p.hold_arrival("Vella finished.", "en", 101 * S, &epoch);
        gate.store(false, Ordering::Release);
        gate.store(true, Ordering::Release);
        assert!(p.due_held(120 * S, true).is_empty() && p.test_held().is_empty(), "said in a later epoch");
        assert_eq!(p.take_unshown(), ["Vella finished."]);
        // Agent off and on after it came due (the ordinary permit check).
        let epoch = gate.permit().unwrap();
        p.hold_arrival("Tests passed.", "en", 121 * S, &epoch);
        assert!(p.due_held(190 * S, false).is_empty() && p.test_held().len() == 1, "due, waits for may_speak");
        gate.store(false, Ordering::Release);
        gate.store(true, Ordering::Release);
        assert!(p.due_held(191 * S, true).is_empty() && p.test_held().is_empty());
        assert_eq!(p.take_unshown(), ["Tests passed."]);
    }

    /// Bug note 2026-11-12T17-36-58: nobody else spoke on the call since his line began, so his address ends the call.
    #[test]
    fn nobody_else_since_his_line_began() {
        let p = SpeechPolicy::default();
        p.other_line(100 * S);
        assert!(p.nobody_else_since(109 * S, 111 * S), "9 s of quiet before his line");
        assert!(!p.nobody_else_since(103 * S, 105 * S), "a lull of 3 s in a live call");
        assert!(!p.nobody_else_since(99 * S, 103 * S), "a guest's line ended during his");
        p.other_voice("process:discord", Some(110 * S));
        assert!(!p.nobody_else_since(109 * S, 111 * S), "a guest is talking now");
    }

    /// Review of the night pass (13 Nov), non-blocker 2, with the real lines and host times of bug note
    /// 2026-11-12T17-36-58 (archive, 12 Nov 17:34:58–17:36:00): the guest's last line ended at 369440.89 s, Toby's
    /// "Oh, you mute that low." at 369455.03 s, then "Okay, Hanggal, I'm back." began at 369455.08 s, "I am back for
    /// sure now, Hamdow." at 369491.94 s and "Can you hear me? Hi Dal." at 369500.77 s.
    #[test]
    fn his_address_ends_the_call_only_after_his_own_call_talk_or_when_he_is_back() {
        let ms = |x: u64| x * 1_000_000;
        let p = SpeechPolicy::default();
        p.other_line(ms(369_440_892));
        p.toby_call_line(ms(369_444_417)); // "Anyways, Angel, I think I'm gonna go try to figure out something."
        p.toby_call_line(ms(369_448_185)); // "So yeah guys."
        p.toby_call_line(ms(369_455_025)); // "Oh, you mute that low."
        assert!(p.address_ends_call(ms(369_455_081), ms(369_488_770), true), "\"Okay, Hanggal, I'm back.\" ends it");
        assert!(!p.address_ends_call(ms(369_455_081), ms(369_488_770), false), "the same address without \"back\" right after his own call talk");
        assert!(p.address_ends_call(ms(369_491_937), ms(369_496_258), false), "\"I am back for sure now\": 36.9 s after his last call line");
        assert!(p.address_ends_call(ms(369_500_766), ms(369_505_086), false), "\"Can you hear me? Hi Dal.\"");
        // He talks to his friends for more than 8 s, then asks Heimdall something: the call stays on.
        let p = SpeechPolicy::default();
        p.other_line(100 * S);
        p.toby_call_line(112 * S);
        p.toby_call_line(118 * S);
        assert!(p.nobody_else_since(119 * S, 121 * S), "the guests were quiet 19 s");
        assert!(!p.address_ends_call(119 * S, 121 * S, false), "but he was talking to them 1 s ago");
        assert!(p.address_ends_call(127 * S, 129 * S, false), "9 s of quiet from everyone");
        p.other_voice("process:discord", Some(128 * S));
        assert!(!p.address_ends_call(127 * S, 129 * S, true), "a guest is talking now, even when he says he is back");
    }
    // ---- end quiet hold ----

    /// ---- dup1214 ---- a line held for the arrival settle or Toby's silence keeps what it voices (the relay's message,
    /// a `speak` call), read where it was held; one held with none keeps none, whatever is in scope when it is released.
    #[test]
    fn held_lines_keep_the_provenance_they_were_held_under() {
        let pm = permit();
        let relay = Provenance { origin: vec!["emergency-cover:mirror:mcp_t:7".into()], call: None, answers: None };
        let call = Provenance { origin: vec![], call: Some("speak:call-9".into()), answers: None };
        let p = SpeechPolicy::default();
        p.arrived(100 * S);
        relay.scope(|| p.hold_arrival("Vella finished.", "en", 101 * S, &pm));
        p.hold_arrival("App line.", "en", 102 * S, &pm);
        // A notice run's job queued under a call, skipped while he talked: held for quiet with it.
        call.scope(|| p.notice_job(7, "en", &pm, None));
        p.hold_quiet("Tests passed.", p.forget_job(7).unwrap(), 103 * S);
        let held = p.test_held();
        let got: Vec<(&str, &Provenance)> = held.iter().map(|l| (l.text.as_str(), &l.provenance)).collect();
        assert_eq!(got, [("Vella finished.", &relay), ("App line.", &Provenance::default()), ("Tests passed.", &call)]);
        // The scope nests and restores; an empty one clears what was in scope (no borrowed identity).
        relay.scope(|| {
            assert_eq!(Provenance::current(), relay);
            Provenance::default().scope(|| assert_eq!(Provenance::current(), Provenance::default()));
            call.scope(|| assert_eq!(Provenance::current(), call));
            assert_eq!(Provenance::current(), relay);
        });
        assert_eq!(Provenance::current(), Provenance::default());
    }
}
