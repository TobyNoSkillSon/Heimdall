//! Who a line on the user's own microphone shows as (live bug, 14 Dec): one Mac microphone, two people. A separate
//! 160 ms line got no verdict (`Unverified`, reason `too_short`) after his print had identified him, yet it was
//! archived, shown and handed to the agent's context as "Toby". Once the print has identified him (`voice_identity_on`),
//! a line on a microphone the print judges (`voice_judged`: the Mac's primary microphone, the phone's own audio) shows
//! as Toby only when a check verified it his (`toby_line`). The label is all this changes: the line's routing (context,
//! persona mode, `his_mic_line`) and its authority stay as mic_voice.rs sets them. Labels, by what is known (review
//! 14 Dec: "Unknown" had stood for both "no verdict" and "someone else"):
//!
//! - "Toby": verified his, or his microphone before identity (a fresh install, a print that has verified none of his
//!   lines), as before.
//! - [`UNVERIFIED`] ("Unverified"): a final no check verified his and none called someone else's (too short, unclear,
//!   a span doubt, a late or missing answer). Context only, under its own label: never his chat (chat_history.rs reads
//!   "Toby" only), never his authority; his wake key (⌃⌘\, hotkeys.rs) may still claim it (`unverified_his`).
//! - "Unknown": a voice a check called someone else's (`Line::Unknown`, playback) with no name; a listened guest
//!   (`Line::Guest`) keeps their name; Heimdall's own voice and echo stay "Heimdall".
//! - Partials, before any verdict: the microphone itself ([`partial_source_label`]: "Mic", or "Phone" for the phone's
//!   live microphone) until a check verifies the line (an early send verifies it), never a verdict nobody gave.
//! - A microphone the print never judges (a secondary one) keeps its label: nothing there can ever be verified.
//! - The label is settled again when the line is admitted (`settle_mic_label`): the Mac's verdict on a phone line's
//!   copy (phone_wins.rs) can verify it, or call it someone else's, after its final was labelled.
//! - His wake key still claims his unverified line as his turn, as on 6 Dec: the line it carried shows as Toby from
//!   then on.
//! - Speech no check heard as his (bug note 2026-12-14T19-46-59, two people on one Mac microphone): an early send's
//!   check verified his first words; the second person goes on in the same utterance, and its final's whole-line
//!   check is only a plain doubt (unclear, late, unanswered). That early verification covered none of the later
//!   speech, so it no longer stands: the line is Unverified (`final_doubts_early_verdict`, `MicVoices::toby_reach`).
//!   Nobody is named: no verdict is never shown as another person.
use super::*;

/// The label of a final on his judged microphone that no check verified his and none called someone else's, once his
/// print has identified him. Never a name: a rename (voice_names.rs) must refuse it like "Unknown".
pub(super) const UNVERIFIED: &str = "Unverified";
/// The label of a voice a check called someone else's, with no name of its own.
pub(super) const UNKNOWN: &str = "Unknown";
/// The neutral label of a partial on his judged microphone that no check has verified yet: the microphone, not a
/// verdict. Shown live only; a final always gets a verdict's label.
pub(super) fn partial_source_label(phone: bool) -> &'static str {
    if phone { "Phone" } else { "Mic" }
}
/// Whether `reason` is the span check's (mic_voice.rs `spans_verdict`: `mixed`, `span_*`, `fragment`, `fragments`):
/// his whole-line verdict did not hold for every span of the line; or `unheld` (15 Dec): some of the line's speech had
/// left the microphone's audio, so no check could hold for all of it.
pub(super) fn span_doubt(reason: &str) -> bool {
    reason == "mixed" || reason == "unheld" || reason.starts_with("span_") || reason.starts_with("fragment")
}

impl Pipeline {
    /// At the final, before its label or authority: a final that says the line is not his undoes a verification an
    /// early send gave the same line id on another judged stretch. Loki (loki.rs `loki_voice`) and the phone's
    /// reconciliation (phone_wins.rs) read that verification directly, so it must not outlive a contrary final:
    /// - `contrary`: the final is Heimdall's own (its voice, its echo heard back, the wake sound) or an app's playback;
    /// - its voice is someone else's (`Unknown`, whatever the reason) or Heimdall's;
    /// - a span check found the line not wholly his (`span_doubt`): someone else's span (`mixed`, Unknown) loses the
    ///   line for good; a doubt (Unverified) leaves it his microphone's line (`Line::Owner`, unverified), which his wake
    ///   key can still claim (`unverified_his`).
    ///
    /// A plain doubt (`Unverified` for too little audio, a late or missing answer) keeps the early verdict only for the
    /// speech the early send's check heard: the early send judged his words and nothing contradicts it. A final whose
    /// words go on past the latest word a `Toby` verdict of this line covered (`toby_reach`; its latest word starts at
    /// or after that word's end) holds speech no check heard as his: on a plain doubt the early verdict goes (bug note
    /// 2026-12-14T19-46-59: a second person speaking on after his early-sent words on one microphone was labelled and
    /// sent as his). A rolled line's final is never such a plain doubt while any of
    /// its speech went unchecked or a piece was not clearly his: its pieces are judged whatever the whole-line check
    /// said (mic_voice.rs `rolled_doubt`), so the reason is a span doubt and the early verdict goes. Nothing here grants: only this final's own `Toby` verdict on a
    /// line that is not playback does (utterances.rs). The phone is never span-checked, so the phone's reconciliation is
    /// untouched; a Mac copy cleared here gives a waiting phone line no `Verified` verdict.
    pub(super) fn final_doubts_early_verdict(&mut self, id: &str, heard: Option<&mic_voice::Heard>, contrary: bool) {
        use super::heimdall_voice::MicVoice;
        let not_his = heard.is_some_and(|h| matches!(h.voice, MicVoice::Unknown | MicVoice::Heimdall));
        let doubted = heard.is_some_and(|h| h.voice != MicVoice::Owner && span_doubt(h.reason));
        let unheard = heard.is_some_and(|h| h.voice != MicVoice::Owner && self.toby_reach(id).is_some_and(|reach| h.last_start >= reach));
        if !(contrary || not_his || doubted || unheard) || !self.voice_verified(id) { return }
        let (voice, reason) = heard.map_or((None, ""), |h| (Some(h.voice), h.reason));
        eprintln!("voice: {id} verified early, its final is {reason} ({voice:?}, contrary {contrary}, unheard speech {unheard}): no longer verified");
        self.mic_voices_unverify(id);
    }
    /// Whether a line on his microphone `source` shows as "Toby": `verified` says a check verified it his.
    pub(super) fn shows_as_toby(&self, source: &str, verified: bool) -> bool {
        verified || !self.voice_identity_on() || !self.voice_judged(source)
    }
    /// The label of the open utterance's partial line on `source`, one of the user's microphones.
    pub(super) fn partial_mic_label(&self, source: &str) -> String {
        let id = self.active.get(source).map(|u| format!("{}:{}", self.session.file_name().unwrap().to_string_lossy(), u.id));
        let verified = id.is_some_and(|id| self.voice_verified(&id));
        if self.shows_as_toby(source, verified) { "User".into() } else { partial_source_label(self.phone_source(source)).into() }
    }
    /// At admission: the label of a line on his judged microphone follows the voice verdict it has now (a phone line's
    /// Mac copy may have given one since its final). A line shown as "Toby" or [`UNVERIFIED`] that a check called someone
    /// else's shows as the listened guest's name or "Unknown"; one shown as "Toby" that no check verified shows as
    /// [`UNVERIFIED`]; one shown as [`UNVERIFIED`] that a check has since verified his shows as "Toby". "Unknown" is
    /// never turned back into his (phone_wins.rs, night 1130), and "Heimdall" (its voice, its echo) is never touched.
    /// The transcript and the archive follow.
    pub(super) fn settle_mic_label(&mut self, final_: &mut AgentFinal) -> Result<()> {
        if !self.user_source(&final_.source) || !self.voice_judged(&final_.source) || self.own_audio(&final_.source) {
            return Ok(());
        }
        let id = final_.observation.id.clone();
        let his = self.toby_line(&final_.source, &id);
        let label = match (final_.observation.speaker.as_str(), self.line_voice(&id)) {
            ("User" | UNVERIFIED, Some(mic_voice::Line::Guest(name))) => name.clone(),
            ("User" | UNVERIFIED, Some(mic_voice::Line::Unknown)) => UNKNOWN.to_owned(),
            ("User", _) if !his => UNVERIFIED.to_owned(),
            (UNVERIFIED, Some(mic_voice::Line::Owner)) if his => "User".to_owned(),
            _ => return Ok(()),
        };
        final_.observation.speaker = label.clone();
        final_.turn.role = if label == "User" { decide::Role::Toby } else { decide::Role::Other(label.clone()) };
        let source = final_.source.clone();
        // The line goes on whatever the archive says (a disk below its floor): only its archived label waits.
        if let Err(e) = self.show_mic_line_as(&source, &id, &label) { eprintln!("voice: label of {id} not archived: {e:#}"); }
        Ok(())
    }
    /// The line `id` of `source` shows as `label` from now on: its transcript line and its archived row.
    pub(super) fn show_mic_line_as(&mut self, source: &str, id: &str, label: &str) -> Result<()> {
        if let Some(n) = id.rsplit(':').next().and_then(|n| n.parse::<u64>().ok()) {
            if let Some((line, _)) = self.labels.get_mut(&n) {
                if let Some(l) = line.label.as_mut() { l.speaker = label.to_owned(); }
                let line = line.clone();
                self.ui(ui::UiUpdate::Transcript(line));
            }
        }
        self.index.relabel(source, &[id.to_owned()], label)
    }
    /// A line on his microphone shown as [`UNVERIFIED`] that no check called someone else's (`Line::Owner`): his own
    /// key may still claim it (hotkeys.rs, bug note 2026-12-06T21-17-22). Never a line shown as "Unknown" or a guest's.
    pub(super) fn unverified_his(&self, speaker: &str, id: &str) -> bool {
        speaker == UNVERIFIED && matches!(self.line_voice(id), Some(mic_voice::Line::Owner))
    }
}
