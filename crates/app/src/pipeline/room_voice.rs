//! People in the room, heard on Toby's own microphone (night 1128, bug note 2026-11-28T05-39-06 item 2; Toby, 28 Nov:
//! "if there is someone in the room and you can hear us through the mic, I can just tell you, hey, listen to this guy,
//! and then you should be able to listen to him exactly like you're listening to me, and he'll be able to interrupt
//! you… just normal working").
//!
//! The speaker tracker (Nemotron, speakers_runtime.rs) runs on call sources only; his microphone's lines are judged
//! whole against his voice print (mic_voice.rs). A line judged not his (`MicVoice::Unknown`, not playback, not Heimdall's
//! echo) now gets a voice label from the same voice store the tracker names into (`speakers.json`):
//!
//! - a named person it matches (`EnrollmentStore::identify`, the people's calibrated cutoff): their name;
//! - a coded voice it matches (`voice_match`): that code, its sample kept when the line is a safe sample;
//! - otherwise, only for a safe sample (`Heard::codable`: 1.5 s of speech at speaking level, nothing of Heimdall's or an
//!   app's around it), a new coded voice "Speaker Sat 28 Nov 21h #1" heard in "Microphone".
//!
//! The line is archived and shown under that label, so `name_voice` (voice "latest" too) names the person and
//! `listen_to` turns listening on, as for a call guest. While a person is listened to, their line on his microphone is
//! `Line::Guest`: it wakes Heimdall as his does (his name, "send it"; never d1 alone, never his `listen_to` authority,
//! never a card answer), and the agent sees it marked `(listened to)`. Their voice also stops Heimdall's speech as his
//! does (pipeline/barge_in.rs, `heimdall_voice::barge_verdict_at`), until he turns it off. A person not listened to
//! stays context, labelled, and never interrupts.
use super::heimdall_voice::MicVoice;
use super::*;
use speakers::identity::{Identity, NOT_GUESTS};

/// Where a voice coded from his microphone was heard (`CodedVoice::heard_in`).
pub(super) const HEARD_IN: &str = "Microphone";

impl Pipeline {
    /// The voice label of a line on his microphone that is not his (`heard` judged it `Unknown`): a name, a code, or
    /// none (no embedding, nothing matched and not a safe sample, or the store could not be written). `quote`: its words.
    pub(super) fn room_voice(&mut self, source: &str, utterance: &str, heard: &mic_voice::Heard, quote: &str, at_ns: u64) -> Option<String> {
        let embedding = heard.embedding.as_ref()?;
        if heard.voice != MicVoice::Unknown {
            return None;
        }
        let shared = self.enrollment_lock.clone();
        let found = (|| -> Result<Option<(String, &'static str)>> {
            let _guard = shared.lock().unwrap();
            let mut store = self.load_store()?;
            if let Identity::Known { name, .. } = store.identify(embedding) {
                // Never Toby's or Heimdall's name for a voice his print and Heimdall's both turned down.
                return Ok((!NOT_GUESTS.iter().any(|g| g.eq_ignore_ascii_case(&name))).then_some((name, "named")));
            }
            let now = speakers::naming::local_now();
            if let Some(code) = store.voice_match(embedding) {
                // Its sample is kept only when safe and matched on its own samples (no second hop), up to the cap.
                let keep = heard.codable && store.anchored(&code, embedding)
                    && store.voices.get(&code).is_some_and(|v| v.embeddings.len() < speakers::identity::VOICE_SAMPLES);
                if keep {
                    store.heard_voice(&code, vec![embedding.clone()], now.ms, &now.day)?;
                    store.save(&self.data.join("speakers.json"))?;
                }
                return Ok(Some((code, "coded")));
            }
            if !heard.codable || store.ignored_match(embedding).is_some() {
                return Ok(None);
            }
            let code = store.code_voice(vec![embedding.clone()], HEARD_IN, quote, now.ms, &now.stamp, &now.day)?;
            store.save(&self.data.join("speakers.json"))?;
            Ok(Some((code, "new")))
        })();
        let found = match found {
            Ok(found) => found,
            Err(e) => {
                eprintln!("Room voice not labelled: {e:#}");
                None
            }
        };
        let (label, how) = found?;
        let listened = self.listened.lock().unwrap().contains(&label);
        let _ = self.index.evidence.event("room_voice", source, &[utterance.to_owned()], at_ns,
            serde_json::json!({"schema":1,"label":label,"how":how,"listened":listened,"codable":heard.codable}));
        Some(label)
    }
}
