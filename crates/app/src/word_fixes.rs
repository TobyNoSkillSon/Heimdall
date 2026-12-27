//! Only accepted spellings leave memory. No transcript, speaker or rejected-word ledger.
use std::collections::BTreeMap;

pub(crate) fn eligible(word: &str) -> bool {
    let lower = word.trim().to_lowercase();
    let first = lower
        .split(|c: char| !c.is_alphabetic())
        .next()
        .unwrap_or("");
    !matches!(
        first,
        "" | "unknown"
            | "guest"
            | "speaker"
            | "call"
            | "user"
            | "unnamed"
            | "unidentified"
            | "system"
            | "mic"
            | "microphone"
            | "latest"
            | "anonymous"
    ) && word.chars().count() <= 64
        && word
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '\'' | '’'))
}
pub(crate) fn guests(names: &std::collections::BTreeSet<String>) {
    listen::vocabulary::set_guest_words(names.iter().filter(|n| eligible(n)).cloned().collect());
}
fn valid(word: &str) -> bool {
    eligible(word) && word.chars().all(char::is_alphanumeric)
}
fn read(data: &std::path::Path) -> anyhow::Result<Vec<String>> {
    let path = data.join("recognition/words.json");
    if !path.try_exists()? {
        return Ok(vec![]);
    }
    let words: Vec<String> = serde_json::from_slice(&std::fs::read(path)?)?;
    anyhow::ensure!(
        words.len() <= 32 && words.iter().all(|w| valid(w)),
        "Invalid recognition words"
    );
    Ok(words)
}
pub(crate) fn load(data: &std::path::Path) {
    listen::vocabulary::set_accepted_words(read(data).unwrap_or_default());
}
#[derive(Default)]
pub(crate) struct Fixes {
    seen: BTreeMap<String, u64>,
    offer: Option<(String, u64)>,
    reply_at: Option<u64>,
}
impl Fixes {
    pub(crate) fn owner_woke(&mut self, at: u64) {
        if self.offer.is_some() && self.reply_at.is_some_and(|t| t != at) {
            self.cancel();
        }
        if self.offer.is_some() {
            self.reply_at = Some(at);
        }
    }
    pub(crate) fn cancel(&mut self) {
        self.reply_at = None;
        self.offer = None;
    }
    pub(crate) fn apply(
        &mut self,
        data: &std::path::Path,
        action: &str,
        word: &str,
        at: u64,
        words: &str,
    ) -> anyhow::Result<String> {
        let mut saved = read(data)?;
        if saved
            .iter()
            .any(|w| w.to_lowercase() == word.to_lowercase())
        {
            return Ok("Already in recognition vocabulary.".into());
        }
        let answer = self.check(action, word, at, words)?;
        if action == "accept" {
            anyhow::ensure!(saved.len() < 32, "Recognition vocabulary full");
            saved.push(word.into());
            agent::runtime::atomic_write(
                &data.join("recognition/words.json"),
                &serde_json::to_vec(&saved)?,
            )?;
            listen::vocabulary::set_accepted_words(saved);
            self.cancel();
        }
        Ok(answer)
    }
    fn check(&mut self, action: &str, word: &str, at: u64, words: &str) -> anyhow::Result<String> {
        anyhow::ensure!(valid(word), "Use one corrected word");
        let key = word.to_lowercase();
        if action == "correction" {
            anyhow::ensure!(
                words
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|s| s.to_lowercase() == key),
                "Correction missing from owner message"
            );
            self.seen
                .retain(|_, t| at.saturating_sub(*t) <= 86_400_000_000_000);
            if self.seen.len() >= 64 && !self.seen.contains_key(&key) {
                self.seen.clear();
            }
            let previous = self.seen.insert(key.clone(), at);
            if previous.is_some_and(|t| t < at) {
                self.seen.remove(&key);
                self.reply_at = None;
                self.offer = Some((word.into(), at));
                return Ok(format!("Ask once: Should I add “{word}” to speech recognition? Wait for the owner's reply."));
            }
            return Ok("No offer yet.".into());
        }
        anyhow::ensure!(
            self.reply_at == Some(at)
                && self
                    .offer
                    .as_ref()
                    .is_some_and(|(w, t)| w == word && at > *t && at - *t <= 120_000_000_000),
            "No matching recent offer"
        );
        if action == "decline" {
            self.cancel();
            return Ok("Skipped.".into());
        }
        let reply = words
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();
        anyhow::ensure!(
            action == "accept"
                && (matches!(
                    reply.as_str(),
                    "yes" | "yes please" | "add it" | "yes add it" | "tak"
                ) || reply == format!("add {key}")),
            "Need the owner's explicit acceptance"
        );
        Ok(format!("Added {word} for the next transcription."))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guarded_labels() {
        for label in [
            "Guest 3",
            "Unknown",
            "Speaker Fri 23 Oct 21h #3",
            "Call",
            "guest12",
            "Anonymous",
            "user",
            "Mic",
            "Speaker-4",
            "A\nB",
        ] {
            assert!(!eligible(label));
        }
        assert!(eligible("Łucja"));
    }
    #[test]
    fn distinct_corrections_then_matching_fresh_acceptance() {
        let mut f = Fixes::default();
        for t in [1, 1, 2] {
            assert_eq!(
                f.check("correction", "Ivy", t, "I said Ivy.")
                    .unwrap()
                    .contains("“Ivy”"),
                t == 2
            );
        }
        f.owner_woke(3);
        for (w, t, r) in [
            ("Ivy", 2, "yes"),
            ("Ivy", 3, "no"),
            ("Ivy", 3, "yes don't"),
            ("Eva", 3, "yes"),
            ("Ivy", 130_000_000_000, "yes"),
        ] {
            assert!(f.check("accept", w, t, r).is_err());
        }
        assert!(f.check("accept", "Ivy", 3, "Yes.").is_ok());
        f.owner_woke(4);
        assert!(f.check("accept", "Ivy", 4, "Yes").is_err());
    }
}
