//! One utterance heard on two microphones is one utterance (bug note 21 Oct 00:10:14). With the AirPods as the primary
//! and the Shure switched on beside it, both turned "Okay, I have both enabled right now…" into a final (00:10:05.132
//! and .305, spans overlapping by 94%), each final went to the decider, and each woke the agent: two deliveries, the
//! second restarting the turn with the line twice. Every microphone is Toby's (`Pipeline::toby`), so the first final
//! wins and a later final from another microphone that covers the same time with the same words is archived with the
//! first one's id and never reaches the decider or the agent.
use super::*;

/// How long a final stays comparable after it ended.
const KEEP_NS: u64 = 30_000_000_000;
/// The finals kept for comparison.
const KEEP: usize = 16;

struct MicFinal {
    source: String,
    /// Archived by the phone turn's microphone gate (`phone_holds_mic`): another Mac microphone's copy still matches
    /// it, the phone's own line never does (it must reach the agent).
    gated: bool,
    /// Heard on the Mac's primary microphone when it came in (`Pipeline::primary_mic`): the only microphone whose voice
    /// verdict another microphone's copy may take (review 14 Dec). A phone's final, of this stream or one before a
    /// reconnect, never is.
    mac_primary: bool,
    id: String,
    start: u64,
    end: u64,
    words: Vec<String>,
}

#[derive(Default)]
pub(crate) struct HeardTwice {
    recent: VecDeque<MicFinal>,
    /// Finals archived as another microphone's copy: an early send's later final does nothing more for them.
    pub(crate) copies: std::collections::HashSet<String>,
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
}

/// Same speech: the spans overlap by at least half of the shorter one, and at least 80% of the shorter word list is
/// in the other (an early send carries only the words up to its trigger).
fn same_speech(a: &MicFinal, start: u64, end: u64, words: &[String]) -> bool {
    let overlap = a.end.min(end).saturating_sub(a.start.max(start));
    let shorter = (a.end.saturating_sub(a.start)).min(end.saturating_sub(start)).max(1);
    if overlap * 2 < shorter || a.words.is_empty() || words.is_empty() {
        return false;
    }
    let (small, large) = if a.words.len() <= words.len() { (&a.words[..], words) } else { (words, &a.words[..]) };
    let mut pool: Vec<&String> = large.iter().collect();
    let shared = small.iter().filter(|w| pool.iter().position(|p| p == w).map(|i| pool.swap_remove(i)).is_some()).count();
    shared * 5 >= small.len() * 4
}

impl HeardTwice {
    /// The id of the earlier final from another microphone this one repeats; otherwise it is remembered and `None`.
    #[cfg(test)]
    pub(crate) fn check(&mut self, source: &str, id: &str, start: u64, end: u64, text: &str) -> Option<String> {
        self.check_gated(source, id, start, end, text, false)
    }
    /// `check`, for a final the phone turn's gate archives (`gated`). One that is not gated (the phone's own line, a
    /// dictated one, a Mac final after the gate opened) never matches a gated one.
    #[cfg(test)]
    pub(crate) fn check_gated(&mut self, source: &str, id: &str, start: u64, end: u64, text: &str, gated: bool) -> Option<String> {
        self.check_from(source, id, start, end, text, gated, false)
    }
    /// `check_gated`, remembering whether the final came from the Mac's primary microphone (`mac_primary`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_from(&mut self, source: &str, id: &str, start: u64, end: u64, text: &str, gated: bool, mac_primary: bool) -> Option<String> {
        while self.recent.front().is_some_and(|f| f.end.saturating_add(KEEP_NS) < start) || self.recent.len() >= KEEP {
            self.recent.pop_front();
        }
        let heard = words(text);
        // night1113 phone-mic follow-up (build 12 review: "during a phone turn a line dictated at the Mac could be
        // dropped as a duplicate"): a gated final never reached the agent, so it is no first that won. Only another
        // gated final repeats it; a line that goes on (the phone's own, a line dictated to Vella, a Mac final after the
        // gate opened) never matches it.
        if let Some(first) = self.recent.iter().find(|f| f.source != source && (gated || !f.gated) && same_speech(f, start, end, &heard)) {
            self.copies.insert(id.to_owned());
            return Some(first.id.clone());
        }
        self.recent.push_back(MicFinal { source: source.into(), gated, mac_primary, id: id.into(), start, end, words: heard });
        None
    }
    // ---- night 1128 phone mic wins (lane E, pipeline/phone_wins.rs) ----
    /// The earlier final from another microphone (not gated) this one repeats, without remembering this one: a Mac
    /// final held for the phone's copy must not become the first that wins over it.
    pub(crate) fn earlier(&self, source: &str, start: u64, end: u64, text: &str) -> Option<String> {
        let heard = words(text);
        self.recent.iter().find(|f| f.source != source && !f.gated && same_speech(f, start, end, &heard)).map(|f| f.id.clone())
    }
    // ---- night 1128 review fixes (phone copy keeps the Mac's voice verdict, pipeline/phone_wins.rs) ----
    /// Every earlier final from the Mac's primary microphone (gated or not) that is the same speech, newest last.
    /// Review 14 Dec: only these carry a voice verdict a phone line may take, or make a phone line's wait for the Mac's
    /// copy pointless. Before, any other source counted, so after a reconnect the previous phone stream's final (a new
    /// source id) passed for the Mac's copy, and its verification authorised the new stream's line.
    pub(crate) fn mac_primary_ids(&self, source: &str, start: u64, end: u64, text: &str) -> Vec<String> {
        let heard = words(text);
        self.recent.iter().filter(|f| f.mac_primary && f.source != source && same_speech(f, start, end, &heard)).map(|f| f.id.clone()).collect()
    }
    // ---- end night 1128 review fixes ----
    // ---- end night 1128 phone mic wins ----
}

/// Same speech between two finals' spans and texts (`same_speech`, for `phone_wins`).
pub(super) fn same_line(a: (u64, u64, &str), b: (u64, u64, &str)) -> bool {
    let first = MicFinal { source: String::new(), gated: false, mac_primary: false, id: String::new(), start: a.0, end: a.1, words: words(a.2) };
    same_speech(&first, b.0, b.1, &words(b.2))
}

impl Pipeline {
    /// Archives a microphone final that repeats another microphone's (`HeardTwice`) and reports whether it did.
    /// `gated`: the phone turn's microphone gate archives this final if it is not a copy.
    pub(super) fn archive_heard_twice(&mut self, final_: &AgentFinal, gated: bool) -> Result<bool> {
        if !self.user_source(&final_.source) {
            return Ok(false);
        }
        let primary = self.primary_mic(&final_.source);
        let Some(first) = self.heard_twice.check_from(&final_.source, &final_.observation.id, final_.start, final_.end, &final_.observation.text, gated, primary) else {
            return Ok(false);
        };
        let mut record = serde_json::json!({"status":"heard_on_another_microphone","same_as":first,"given_to_agent":false,"would_wake":false});
        if let Some(e) = &final_.audio_error { record["audio_error"] = serde_json::json!(e); }
        self.decisions += 1; // A completed disposition, without inference.
        self.index.record(&final_.observation, &final_.source, final_.start, final_.end, &final_.words, &final_.notes, &record)?;
        crate::diagnostics::event_stream(&serde_json::json!({"event":"final","dry_run":self.settings.dry_run,"id":final_.observation.id,"source":final_.observation.source,"speaker":final_.observation.speaker,"text":final_.observation.text,"decision":record,"would_wake":false}));
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const S: u64 = 1_000_000_000;
    const LINE: &str = "Okay, I have both enabled right now. We have the um AirPods and we have the Shure microphone.";

    /// The 21 Oct 00:10:05 pair: Shure first, AirPods 173 ms later, same words, spans overlapping by 94%.
    #[test]
    fn the_same_line_on_two_microphones_is_one_utterance() {
        let mut h = HeardTwice::default();
        assert_eq!(h.check("mic:shure:32", "u393", 1_256_021_057_558_375, 1_256_031_937_558_375, LINE), None);
        assert_eq!(h.check("mic:airpods:26", "u394", 1_256_021_634_762_833, 1_256_033_874_762_833, LINE).as_deref(), Some("u393"));
        // A third microphone is the same utterance too.
        assert_eq!(h.check("mic:built-in", "u395", 1_256_021_100_000_000, 1_256_032_000_000_000, LINE).as_deref(), Some("u393"));
        assert!(h.copies.contains("u394") && h.copies.contains("u395") && !h.copies.contains("u393"));
    }

    /// The recognisers differ a little between microphones; an early send carries only the words up to its trigger.
    #[test]
    fn small_recognition_differences_and_an_early_partial_still_match() {
        let mut h = HeardTwice::default();
        assert_eq!(h.check("mic:a", "1", 10 * S, 20 * S, LINE), None);
        let variant = "Okay I have both enabled right now. We have the AirPods and we have the sure microphone.";
        assert_eq!(h.check("mic:b", "2", 10 * S + S / 2, 21 * S, variant).as_deref(), Some("1"));
        let mut h = HeardTwice::default();
        assert_eq!(h.check("mic:a", "1", 10 * S, 13 * S, "Heimdall, can you check"), None);
        assert_eq!(h.check("mic:b", "2", 10 * S, 16 * S, "Heimdall, can you check the log for me?").as_deref(), Some("1"));
    }

    /// Worst cases that must stay two utterances: the same microphone (Toby repeating himself), different words at
    /// the same time, the same words at different times, and empty text.
    #[test]
    fn repeats_on_one_microphone_and_different_speech_stay_separate() {
        let mut h = HeardTwice::default();
        assert_eq!(h.check("mic:a", "1", 10 * S, 11 * S, "Heimdall?"), None);
        assert_eq!(h.check("mic:a", "2", 10 * S, 11 * S, "Heimdall?"), None, "the same microphone is never its own copy");
        assert_eq!(h.check("mic:b", "3", 10 * S, 14 * S, "what's the weather in Warsaw tomorrow"), None, "different words");
        assert_eq!(h.check("mic:b", "4", 40 * S, 41 * S, "Heimdall?"), None, "said again later");
        assert_eq!(h.check("mic:c", "5", 10 * S, 11 * S, ""), None, "no words");
        // Spans that barely touch are not the same speech.
        assert_eq!(h.check("mic:c", "6", 13 * S + S / 2, 20 * S, "what's the weather in Warsaw tomorrow"), None);
        assert!(h.copies.is_empty());
    }

    /// Re-review finding 5: a final the phone turn's gate archived still dedupes the Mac's other microphones, but the
    /// phone's own copy never matches it (it must reach the agent).
    #[test]
    fn a_gated_mac_final_dedupes_mac_copies_but_never_the_phone() {
        let mut h = HeardTwice::default();
        assert_eq!(h.check_gated("mic:shure:1", "1", 10 * S, 12 * S, "and the weekend", true), None);
        assert_eq!(h.check_gated("mic:airpods:1", "2", 10 * S, 12 * S, "and the weekend", true).as_deref(), Some("1"), "another Mac mic");
        assert_eq!(h.check_gated("phone:iphone:1", "3", 10 * S, 12 * S, "and the weekend", false), None, "the phone goes on");
        assert_eq!(h.check_gated("mic:shure:1", "4", 10 * S, 12 * S, "and the weekend", true).as_deref(), Some("3"), "a later Mac copy of the phone's line");
    }
    /// night1113 follow-up (build 12 review): during a phone turn the gate archives the Shure's copy of a line Toby
    /// dictates to Vella at the Mac; the dictated line itself (ungated, from the AirPods) still goes on, and so does a
    /// Mac final that ends after the gate opened. A second gated copy is still one utterance.
    #[test]
    fn a_line_dictated_at_the_mac_is_never_a_copy_of_a_gated_final() {
        let mut h = HeardTwice::default();
        assert_eq!(h.check_gated("mic:shure:1", "1", 10 * S, 14 * S, "dear Anna thanks for the invite", true), None);
        assert_eq!(h.check_gated("mic:airpods:1", "2", 10 * S, 14 * S, "dear Anna thanks for the invite", false), None, "dictated: goes on");
        assert_eq!(h.check_gated("mic:built-in", "3", 10 * S, 14 * S, "dear Anna thanks for the invite", true).as_deref(), Some("1"), "a gated copy");
        assert!(!h.copies.contains("2"));
        // The gate opened between the two microphones' finals: the later one is heard.
        let mut h = HeardTwice::default();
        assert_eq!(h.check_gated("mic:shure:1", "4", 30 * S, 33 * S, "Heimdall what time is it", true), None);
        assert_eq!(h.check_gated("mic:airpods:1", "5", 30 * S, 33 * S + S / 2, "Heimdall what time is it", false), None);
    }
    /// Review 14 Dec: only a final remembered as the Mac's primary microphone's is evidence for a phone line. The
    /// previous phone stream's final (a new source id after a reconnect) and another Mac microphone's still dedupe as
    /// before, but never count as the Mac's copy.
    #[test]
    fn only_the_macs_primary_microphone_is_the_macs_copy() {
        let mut h = HeardTwice::default();
        let line = "Heimdall, add milk to the shopping list";
        // All three finals stay inside the 30 s window (`KEEP_NS`) and never overlap each other, so none is evicted
        // or archived as another's copy before the assertions below.
        assert_eq!(h.check_from("phone:iphone:7", "1", 10 * S, 12 * S, line, false, false), None);
        assert_eq!(h.check_from("mic:shure:1", "2", 20 * S, 22 * S, line, false, false), None);
        assert_eq!(h.check_from("mic:built-in:1", "3", 30 * S, 32 * S, line, false, true), None);
        assert_eq!(h.recent.len(), 3, "every final is still remembered");
        // The evidence is there: the new stream's line matches the old stream's and the extra microphone's finals.
        assert_eq!(h.earlier("phone:iphone:8", 10 * S, 12 * S, line).as_deref(), Some("1"));
        assert_eq!(h.earlier("phone:iphone:8", 20 * S, 22 * S, line).as_deref(), Some("2"));
        // ...yet neither carries the Mac's voice verdict.
        assert!(h.mac_primary_ids("phone:iphone:8", 10 * S, 12 * S, line).is_empty(), "the old stream is not the Mac");
        assert!(h.mac_primary_ids("phone:iphone:8", 20 * S, 22 * S, line).is_empty(), "an extra Mac microphone has no verdict");
        assert_eq!(h.mac_primary_ids("phone:iphone:8", 30 * S, 32 * S, line), ["3"]);
        assert!(h.mac_primary_ids("mic:built-in:1", 30 * S, 32 * S, line).is_empty(), "never its own copy");
        // Dedup is unchanged: the new stream's copy of the old stream's line is still one utterance.
        assert_eq!(h.check_from("phone:iphone:8", "4", 10 * S, 12 * S, line, false, false).as_deref(), Some("1"));
        assert!(h.copies.contains("4"));
    }
    /// The comparison window is bounded: old finals leave it, and it never holds more than `KEEP`.
    #[test]
    fn old_finals_leave_the_window() {
        let mut h = HeardTwice::default();
        for i in 0..40u64 {
            assert_eq!(h.check("mic:a", &i.to_string(), i * 60 * S, i * 60 * S + S, &format!("line {i}")), None);
            assert!(h.recent.len() <= KEEP);
        }
        assert_eq!(h.recent.len(), 1, "everything older than 30 s after its end is gone");
    }
}
