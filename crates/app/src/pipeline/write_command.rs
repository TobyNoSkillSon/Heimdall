//! "write …" spoken (Toby, 16 Nov 12:44-12:47): "you are supposed to just copy and then paste. You're not supposed to
//! target any boxes… I select the field and you just blindly paste in… One quick command, just send it."
//!
//! The paste is checked (17 Nov): a refused or unreached write goes to the agent so it says so, an unconfirmed one is
//! an island line ([`report`]).
//!
//! A final of his own on a Mac microphone that opens with "write" / "napisz" (or the assistant's name and then the
//! word, `decide::write`) puts the rest of the line at the caret of whatever has focus, at once, by the app itself: no
//! decider question, no agent turn, nothing targeted or read (`heimdall_computer::caret`). A separate last word "send"
//! ("wyślij") presses Return after it. The line is archived as said and reaches the agent's context marked
//! [`WRITTEN_PREFIX`], never as a wake, and it is never sent early.
//!
//! Only his voice, verified: his primary microphone (the only one his voice print is checked on; never another
//! microphone, the phone's, which may be in another room, nor a call's audio) and a line his print says is his (not
//! Heimdall's own voice, its echo, playback, an unknown voice, or no verdict), outside Vella dictation. With
//! Listening off there is no microphone and no final, so nothing is written.
use super::*;

/// What the agent's copy of a written line starts with (the archive keeps his words as said).
pub(crate) const WRITTEN_PREFIX: &str = "[written at the caret] ";

/// Puts `text` at the caret of the focused text field (Return after it when `send`), checked before and read back
/// after (`heimdall_computer::caret`), and returns one line: `WRITTEN: …` only when the text was seen in the field.
pub(crate) fn paste(text: &str, send: bool) -> Result<String> {
    #[cfg(target_os = "macos")]
    {
        heimdall_computer::caret::write(&mut heimdall_computer::caret::MacCaret::default(), &mut heimdall_computer::mac::MacField::default(), text, send)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (text, send);
        anyhow::bail!("NOT_WRITTEN: only on macOS")
    }
}

/// Where a spoken write's result goes (17 Nov: a write reported done that never arrived).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Report {
    /// Nothing was written: the agent is told (a wake), so it can say so.
    Agent(String),
    /// Pasted, but the field could not confirm it: an island line.
    Island(String),
    /// Seen in the field: the log line is enough.
    Log,
}
pub(crate) fn report(outcome: &Result<String>) -> Report {
    match outcome {
        Ok(line) if line.starts_with("WRITTEN:") => Report::Log,
        Ok(line) => Report::Island(line.clone()),
        Err(e) => Report::Agent(format!(
            "{}'s spoken \"write\" did not reach a text field: {e:#}. Tell them in a few words; do not paste it yourself unless they ask.",
            agent::identity::user()
        )),
    }
}
/// Tells the agent or shows the island line for a spoken write's result (`report`). Without the agent the line goes to
/// the island.
#[cfg_attr(test, allow(dead_code))]
fn tell(tools: &Tools, outcome: &Result<String>) {
    let island = |text: &str| {
        let shown = tools.agent_enabled.permit().and_then(|p| {
            let actions = tools.mcp_actions.actions.as_ref().map_err(|e| anyhow::anyhow!(e.clone()))?;
            actions.notice(&format!("write-at-caret:{}", uuid::Uuid::new_v4()), text, "info", None, &p)
        });
        if let Err(e) = shown {
            eprintln!("write_at_caret: the island line was not shown: {e:#}");
        }
    };
    match report(outcome) {
        Report::Log => {}
        Report::Island(line) => island(&line),
        Report::Agent(text) => {
            if let Err(e) = tools.context_note("write-at-caret", text) {
                eprintln!("write_at_caret: the agent was not told ({e:#})");
                if let Err(e) = outcome {
                    island(&format!("{e:#}"));
                }
            }
        }
    }
}

impl Pipeline {
    /// The write command in his line on `source`, if it is one he may give: his primary microphone, his role, and his
    /// voice print verified (`voice`, mic_voice.rs).
    pub(super) fn write_command(&self, source: &str, role: &decide::Role, voice: Option<heimdall_voice::MicVoice>, text: &str) -> Option<decide::write::WriteCommand> {
        let his = matches!(role, decide::Role::Toby) && voice == Some(heimdall_voice::MicVoice::Owner);
        (his && self.primary_mic(source)).then(|| decide::write::write_command(text)).flatten()
    }

    /// Whether `text`, on his primary microphone, opens a write command: such a line is never sent early (the final
    /// writes it, or goes on as speech when the voice is not verified his).
    pub(super) fn write_line_waits(&self, source: &str, text: &str) -> bool {
        self.primary_mic(source) && decide::write::write_command(text).is_some()
    }

    /// Writes the command's text at the caret and gives the line to the agent as context, never a wake.
    pub(super) fn write_at_caret(&mut self, final_: AgentFinal, command: decide::write::WriteCommand) -> Result<()> {
        if self.archive_heard_twice(&final_, false)? {
            return Ok(());
        }
        let outcome = self.caret_write(&command.text, command.send);
        let AgentFinal { audio_error, observation, source, start, end: end_ns, words, notes, .. } = final_;
        let mut for_agent = observation.clone();
        for_agent.source = self.sources.get(&source).map_or_else(|| display_name_from_id(&source), agent_source_name);
        for_agent.text = format!("{WRITTEN_PREFIX}{}", observation.text);
        if self.agent.is_none() {
            self.agent = Some(AgentRuntime::start(self.settings.clone(), self.data.clone(), self.session.clone(), self.tools.clone(), self.ui)?);
        }
        self.agent.as_ref().unwrap().send(Command::Observe(for_agent.clone()))?;
        self.index.evidence.event("agent_context_routing", &source, std::slice::from_ref(&observation.id), end_ns,
            serde_json::json!({"schema":1,"given_to_agent":true,"policy":"written_at_caret","observation":for_agent}))?;
        // A digest of the text, never the text: the archive's utterance row already holds his words.
        self.index.evidence.event("write_at_caret", &source, std::slice::from_ref(&observation.id), end_ns,
            serde_json::json!({"schema":1,"chars":command.text.chars().count(),"send":command.send,"digest":agent::body_digest(&command.text),
                "result":outcome.as_ref().ok(),"error":outcome.as_ref().err().map(|e| format!("{e:#}"))}))?;
        {
            let mut context = self.tools.send_context.lock().unwrap();
            let mut observed = serde_json::to_value(&for_agent)?;
            observed["start_ns"] = serde_json::json!(start);
            context.observe_at(&for_agent.speaker, &for_agent.text, end_ns, observed);
            self.tools.persist_send_context(&context)?;
        }
        self.pending_text = self.tools.send_context.lock().unwrap().pending_text().lines().map(str::to_owned).collect();
        // The chat shows his line now, as for a decided one (chat_history.rs).
        crate::chat_history::voice_decided(agent::now_ms());
        let mut record = serde_json::json!({"status":"written_at_caret","given_to_agent":true,"would_wake":false});
        if let Some(e) = &audio_error { record["audio_error"] = serde_json::json!(e); }
        self.decisions += 1; // A completed disposition, without inference.
        self.index.record(&observation, &source, start, end_ns, &words, &notes, &record)?;
        crate::diagnostics::event_stream(&serde_json::json!({"event":"final","dry_run":self.settings.dry_run,"id":observation.id,"source":observation.source,"speaker":observation.speaker,"text":observation.text,"decision":record,"would_wake":false}));
        Ok(())
    }

    /// The paste, off the pipeline's thread (it waits for the app to read the pasteboard before putting his back). Tests
    /// record it instead; a replay of archived audio never pastes.
    fn caret_write(&mut self, text: &str, send: bool) -> Result<()> {
        #[cfg(test)]
        {
            self.hooks.caret_writes.push((text.to_owned(), send));
            Ok(())
        }
        #[cfg(not(test))]
        {
            anyhow::ensure!(!self.replay, "replay: nothing pasted");
            let text = text.to_owned();
            let tools = self.tools.clone();
            std::thread::Builder::new().name("write-at-caret".into()).spawn(move || {
                let outcome = paste(&text, send);
                match &outcome {
                    Ok(line) => crate::diagnostics::event_stream(&serde_json::json!({"event":"write_at_caret","result":line})),
                    Err(e) => crate::diagnostics::event_stream(&serde_json::json!({"event":"write_at_caret_failed","error":format!("{e:#}")})),
                }
                tell(&tools, &outcome);
            })?;
            Ok(())
        }
    }
}
