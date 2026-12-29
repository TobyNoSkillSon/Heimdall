//! The MCP tools Heimdall serves to its agent (`Tools`, `agent::mcp::ToolHost`): screen, archive, island, speech,
//! T3 and settings tools.
use super::*;

/// What a card's answers say in a line: "Yes", "Warm and Dark; Other: \"soft\"" for two questions. A question left
/// unanswered says nothing.
pub(crate) fn answer_summary(answers: &[ui::agent_notice::QuestionAnswer]) -> String {
    answers.iter().filter(|a| !a.labels.is_empty() || a.other.is_some()).map(|a| {
        let mut parts = a.labels.clone();
        parts.extend(a.other.as_ref().map(|o| format!("Other: \"{o}\"")));
        parts.join(" and ")
    }).collect::<Vec<_>>().join("; ")
}

/// Commits the answers a spoken choice completed (ask_voice.rs). The island's card is retracted with his words only
/// once the ledger has the answer; a refused commit is an error and the card stays up (R8).
pub(super) fn commit_voice_choice(actions: &agent::actions::Actions, ui: Option<ui::Ui>, id: &str, picks: &[agent::actions::AskAnswer], permit: &agent::delivery::DeliveryPermit, words: &str) -> Result<()> {
    match actions.answer_card(id, picks, permit)? {
        agent::actions::Clicked::Delivered => {
            if let Some(ui) = ui { ui.send(ui::UiUpdate::CloseQuestion { id: id.into(), answer: words.into() }); }
            eprintln!("Question {id} answered by the user's voice: {words:?}");
        }
        // A click or a voice close got there first, and retracted the card itself.
        other => eprintln!("Question {id} answered by voice, but {other:?}"),
    }
    Ok(())
}

/// An `ask` card on the island (questions.rs).
pub(crate) struct OpenQuestion {
    pub(super) permit: agent::delivery::DeliveryPermit,
    /// The card's questions as asked, joined (his words are checked against them).
    pub(super) question: String,
    /// Host clock, when it was shown.
    pub(super) shown_ns: u64,
    /// Every question of the card, in order (a spoken choice answers the first one still open).
    pub(super) items: Vec<agent::actions::AskItem>,
    /// When the card expires (ms since the epoch): an expired card takes no words and no answer (R8).
    pub(super) expires_ms: u64,
    /// Toby's picks so far, one per question he has answered (a Pick from the card, or a spoken choice).
    pub(super) picks: Vec<agent::actions::AskAnswer>,
}
/// What the island's Stop cut (`Tools::stop_pressed`): `playing`, Heimdall was speaking at the press (not merely a
/// line held for Toby); `run`, the run whose reply was cut, if a run's reply was.
#[derive(Clone, Debug, Default)]
pub(crate) struct StopPress {
    pub(crate) playing: bool,
    pub(crate) run: Option<super::speech_policy::RunTag>,
    /// The reply text the press cut (what was playing and queued), and whether Toby was in a call: the `speak` label a
    /// press leaves when no decider line woke the run (pipeline/hotkeys.rs `stop_press`).
    pub(crate) spoken: Vec<String>,
    pub(crate) in_call: bool,
    /// What was playing was a persona's line (persona mode): only it stopped; no label, no note, no run silenced.
    pub(crate) persona: bool,
}
// Scoped to a tracked final answer. The relay permit alone is shared across inputs.
type SetupOrigin = (String, String); // route, delivery id
thread_local! {
    static READ_REPLY: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    static SETUP_REPLY: std::cell::Cell<Option<SetupOrigin>> = const { std::cell::Cell::new(None) };
    /// ---- dup1214 ---- the messages the final answer being said is (`agent_final_answer_from`), taken by its `say`.
    static FINAL_ORIGIN: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Bug note 2026-12-15T02-53-07: the relay input of the one task result the final answer being passed on answers
    /// (`with_reply_input`).
    static REPLY_INPUT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// The line said now was counted on its way already (`Tools::with_line_out`: held by Loki).
    static LINE_OUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The `speak` and `ask` lines the turn whose answer is passed on spoke after its result came in
    /// (`Tools::with_turn_speaks`).
    static TURN_SPEAKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

type SetupReceipt = (SetupOrigin, u64, u64, usize); // origin, epoch, completion time, words

/// Bug note 2026-12-15T02-53-07: what the lines answering one task result (one relay input) came to so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct AnswerLines {
    /// Lines on their way (queued, held, sent to the phone) whose end has not come.
    out: usize,
    /// The relay's final answer to it was passed on (written or silent): no later line of that turn can come.
    final_done: bool,
    /// One of them played to its end, or met his own quiet: the result is settled.
    settled: bool,
    /// Its explicit miss was given (`t3::told::Workers::told_unheard`): never twice.
    missed: bool,
    /// Lines linked to it that went out, ever (`answer_out`).
    linked: usize,
    /// Its turn spoke a line not linked to it (`with_turn_speaks`): that line may have answered it, so no end of its own
    /// lines is a known miss.
    unsure: bool,
}
/// Results followed by `Tools::answer_lines`, at most.
const ANSWERS_KEPT: usize = 64;
/// A `speak` call (its delivery permit's address: the one call's own until it returns), its words and the one task
/// result's relay input its turn answers (`Tools::speak_answers`), kept until the host says that call's line
/// (`take_speak_answers`), at most `SPEAK_ANSWERS_MS`.
static SPEAK_ANSWERS: Mutex<Vec<(usize, String, String, u64)>> = Mutex::new(Vec::new());
const SPEAK_ANSWERS_MS: u64 = 10_000;


#[derive(Default)]
struct SetupPlayback {
    heard: bool,
    jobs: HashMap<u64, (SetupOrigin, u64, agent::delivery::DeliveryPermit, usize)>,
    last: Option<SetupReceipt>,
    verification: Option<SetupReceipt>,
}
impl SetupPlayback {
    // SpeechQueue has one output worker. PlaybackEnded (samples reached output) belongs
    // to the very next terminal event, even when that event is a failure or cancellation.
    fn event(&mut self, event: &speak::SpeechEvent, current: Option<&str>, epoch: u64) {
        use speak::SpeechEvent::*;
        let job = match event {
            PlaybackEnded { .. } => { self.heard = true; return; }
            Cancelled { job, .. } | Failed { job, .. } | Complete { job, .. } => job,
        };
        let heard = std::mem::take(&mut self.heard);
        let Some((origin, queued_epoch, permit, words)) = self.jobs.remove(job) else { return };
        let Complete { completed_at, .. } = event else { return };
        if heard && permit.is_current() && epoch == queued_epoch && current == Some(origin.0.as_str()) && !origin.1.is_empty() {
            let at = agent::now_ms().saturating_sub(completed_at.elapsed().as_millis() as u64);
            if origin.1.starts_with("setup-") {
                self.verification = Some((origin.clone(), epoch, at, words));
            }
            self.last = Some((origin, epoch, at, words));
        }
    }

    fn reply(&self, current: &str, epoch: u64) -> Option<(u64, u64, String)> {
        Self::receipt(self.last.as_ref(), current, epoch)
    }

    fn write_facts(&self, facts: &mut crate::setup_cli::Facts, current: &str, epoch: u64) {
        let (at, words, _) = self.reply(current, epoch).unwrap_or_default();
        facts.last_reply_ms = at;
        facts.last_reply_words = words;
        let receipt = Self::receipt(self.verification.as_ref(), current, epoch);
        let (at, words, id) = receipt.unwrap_or_default();
        facts.last_verify_id = (!id.is_empty()).then_some(id);
        facts.last_verify_ms = at;
        facts.last_verify_words = words;
    }

    fn receipt(receipt: Option<&SetupReceipt>, current: &str, epoch: u64) -> Option<(u64, u64, String)> {
        let ((route, input), recorded_epoch, at, words) = receipt?;
        (route == current && *recorded_epoch == epoch).then(|| (*at, *words as u64, input.clone()))
    }
}

#[cfg(test)]
mod setup_playback_tests {
    use super::*;
    use speak::SpeechEvent;

    fn ended() -> SpeechEvent {
        SpeechEvent::PlaybackEnded { completed_at: std::time::Instant::now() }
    }

    fn complete(job: u64) -> SpeechEvent {
        SpeechEvent::Complete { job, completed_at: std::time::Instant::now(), first_audio_ms: 1.0, real_time_factor: 1.0 }
    }

    fn pending_probe() -> SetupPlayback {
        let gate = Arc::new(agent::delivery::DeliveryGate::new(true));
        let mut playback = SetupPlayback::default();
        for (job, id, words) in [(1, "setup-probe", 3), (2, "ordinary", 8)] {
            playback.jobs.insert(job, (("a".into(), id.into()), 7, gate.permit().unwrap(), words));
        }
        playback
    }

    #[test]
    fn setup_failed_synthesis_after_enqueue_has_no_receipt() {
        let mut playback = pending_probe();
        let mut facts = crate::setup_cli::Facts::default();
        playback.write_facts(&mut facts, "a", 7);
        assert_eq!(facts, crate::setup_cli::Facts::default());
        playback.event(&SpeechEvent::Failed { job: 1, error: "synthesis failed".into() }, Some("a"), 7);
        playback.write_facts(&mut facts, "a", 7);
        assert_eq!(facts, crate::setup_cli::Facts::default());
        assert!(!playback.jobs.contains_key(&1));
    }

    #[test]
    fn setup_unrelated_speech_during_probe_cannot_verify_it() {
        let mut playback = pending_probe();
        playback.event(&ended(), Some("a"), 7);
        playback.event(&complete(2), Some("a"), 7);
        let mut facts = crate::setup_cli::Facts::default();
        playback.write_facts(&mut facts, "a", 7);
        assert_eq!(facts.last_reply_words, 8);
        assert_eq!(facts.last_verify_id, None);
        assert_eq!((facts.last_verify_ms, facts.last_verify_words), (0, 0));
        assert!(playback.jobs.contains_key(&1));
    }

    #[test]
    fn setup_probe_survives_ordinary_playback_before_status() {
        let mut playback = pending_probe();
        playback.event(&ended(), Some("a"), 7);
        playback.event(&complete(1), Some("a"), 7);
        let probe_at = playback.reply("a", 7).unwrap().0;
        playback.event(&ended(), Some("a"), 7);
        playback.event(&complete(2), Some("a"), 7);
        let mut facts = crate::setup_cli::Facts::default();
        playback.write_facts(&mut facts, "a", 7);
        assert_eq!(facts.last_reply_words, 8);
        assert_eq!(facts.last_verify_id.as_deref(), Some("setup-probe"));
        assert_eq!((facts.last_verify_ms, facts.last_verify_words), (probe_at, 3));
        for (route, epoch) in [("b", 7), ("a", 8)] {
            playback.write_facts(&mut facts, route, epoch);
            assert_eq!(facts, crate::setup_cli::Facts::default());
        }
    }

    #[test]
    fn setup_speech_requires_output_then_success_on_the_same_job() {
        let gate = Arc::new(agent::delivery::DeliveryGate::new(true));
        let mut playback = SetupPlayback::default();
        for job in 1..=4 {
            playback.jobs.insert(job, (("a".into(), format!("input-{job}")), 7, gate.permit().unwrap(), 3));
        }
        assert!(playback.reply("a", 7).is_none());
        for terminal in [
            SpeechEvent::Cancelled { job: 1, heard: true },
            SpeechEvent::Failed { job: 2, error: "output failed".into() },
            complete(99), // unrelated line
        ] {
            playback.event(&ended(), Some("a"), 7);
            playback.event(&terminal, Some("a"), 7);
            assert!(playback.reply("a", 7).is_none());
        }
        playback.event(&complete(3), Some("a"), 7);
        playback.event(&ended(), Some("a"), 7);
        assert!(playback.reply("a", 7).is_none());
        playback.event(&complete(4), Some("a"), 7);
        assert_eq!(playback.reply("a", 7).unwrap().1, 3);
        assert!(playback.reply("b", 7).is_none());
        assert!(playback.reply("a", 8).is_none());
    }

    #[test]
    fn setup_1213_unattributed_speech_cannot_borrow_a_pending_delivery() {
        let gate = Arc::new(agent::delivery::DeliveryGate::new(true));
        let mut playback = SetupPlayback::default();
        for job in [1, 2] {
            playback.jobs.insert(job, (("a".into(), format!("input-{job}")), 7, gate.permit().unwrap(), 3));
        }
        for job in [99, 2, 1] {
            playback.event(&ended(), Some("a"), 7);
            playback.event(&complete(job), Some("a"), 7);
            assert_eq!(playback.reply("a", 7).map(|r| r.2), (job != 99).then(|| format!("input-{job}")));
        }
    }

    #[test]
    fn setup_speech_rejects_changed_route_epoch_and_retired_permit() {
        let gate = Arc::new(agent::delivery::DeliveryGate::new(true));
        let mut playback = SetupPlayback::default();
        for (job, route, epoch) in [(1, "b", 7), (2, "a", 8), (3, "a", 7)] {
            playback.jobs.insert(job, (("a".into(), format!("input-{job}")), 7, gate.permit().unwrap(), 3));
            playback.event(&ended(), Some("a"), 7);
            if job == 3 { gate.store(false, Ordering::Release); }
            playback.event(&complete(job), Some(route), epoch);
            assert!(playback.last.is_none());
            assert!(playback.jobs.is_empty());
        }
    }
}

pub struct Tools {
    setup_playback: Mutex<SetupPlayback>,
    pub(crate) send_context: Mutex<decide::send::Conversation>,
    /// His ask for the hand bar's actions (`crate::hand_ask`): this run's only, never restored. (Heimdall T3 only)
    #[cfg(feature = "t3native")]
    pub(crate) hand_ask: Mutex<crate::hand_ask::HandAsk>,
    pub(super) speech_text: Mutex<HashMap<u64,String>>,
    /// The run each queued reply belongs to (`run_speech`): the island's Stop labels its waking line and silences the
    /// rest of that run. Speech that is no run's reply (a quota line, emergency mode) has none.
    pub(super) speech_runs: Mutex<HashMap<u64,super::speech_policy::RunTag>>,
    /// Queued lines of persona mode (`persona_speech`): never a run's reply, so the island's Stop cuts only that line,
    /// with no training label and no note to the agent (review 23 Nov). The persona's own lines carry his speaker label,
    /// so they join the conversation record as his, not Heimdall's; Heimdall's own lines about the mode carry none.
    pub(super) persona_jobs: Mutex<HashMap<u64,Option<String>>>,
    /// Loki's speech jobs (`mcp_actions::LOKI_OP`): their words are never in `speech_text`, so nothing of Heimdall's
    /// (his conversation, talked-over and skipped notes, held lines, the told record) ever reads them.
    pub(super) loki_jobs: Mutex<HashSet<u64>>,
    /// Agent speech jobs stopped because Speaking went off (not because Toby talked): shown as text when their
    /// cancellation arrives.
    pub(super) unheard_by_mode: Mutex<std::collections::HashSet<u64>>,
    /// The reply path (`agent::reply`): what `speak` said this turn, so the final reply never says it again.
    pub(crate) replies: Mutex<agent::reply::Replies>,
    pub(super) reload_data: PathBuf,
    pub(super) reload_intents: Mutex<()>,
    /// 0: no manager (lab fallback), 1: waiting/off, 2: ready or idle.
    pub(crate) engine_signal: Arc<AtomicU8>,
    /// The built-in engine is loading its model (its state is Starting).
    pub(crate) engine_loading: AtomicBool,
    pub(crate) agent_route_epoch: std::sync::atomic::AtomicU64,
    pub(crate) agent_commands: Mutex<Option<mpsc::UnboundedSender<Command>>>,
    /// Inference Engine ▸ API Providers: keys, catalog and the menu's rows.
    pub api: Arc<crate::api_providers::Hub>,
    pub mcp_actions: crate::mcp_actions::Host,
    /// Open `ask` cards: the permit they were asked under, their words, and when they were shown (questions.rs).
    pub(super) pending_questions: Mutex<HashMap<String, OpenQuestion>>,
    /// Recent clicks that answered a card, for the voice-override check (questions.rs).
    pub(super) card_clicks: Mutex<Vec<super::questions::CardClick>>,
    /// Toby's utterances (send-context seq) that d1, his name or "send it" sent to Heimdall: the only speech that
    /// closes a card or overrides a click (questions.rs).
    pub(super) card_speech: Mutex<std::collections::BTreeSet<u64>>,
    pub(super) notice_ui: Mutex<Option<ui::Ui>>,
    pub(super) notice_actions_available: AtomicBool,
    pub(super) watcher_running: AtomicBool,
    pub(super) queue: Mutex<Option<Speech>>,
    /// The Speed slider's sample: its own queue, so it plays whatever the agent's state, and a new sample
    /// replaces the one playing.
    pub(super) sample_queue: Mutex<Option<speak::SpeechQueue>>,
    /// Keeps Jarvis resident for the Speed slider's sample until then (`SampleVoice`).
    pub(crate) sample_hold: Arc<Mutex<Option<std::time::Instant>>>,
    pub(super) sample_generation: Arc<AtomicU64>,
    /// Speaking ▸ Voice: each voice's cached sample, played on a click (`voice_preview`).
    pub(super) voice_previews: super::voice_preview::Previews,
    /// Voice speed in percent of natural (settings `voice_speed_percent`).
    pub voice_speed: Arc<AtomicU16>,
    pub enabled: AtomicBool,
    pub(super) speech_status: Mutex<Option<String>>,
    /// Spoken lines failed in a row since the last one played, and when the last failed (`speech_failed`).
    pub(super) speech_failures: Mutex<(u32, Option<std::time::Instant>)>,
    pub archive_floor: Arc<AtomicU64>,
    pub agent_enabled: Arc<agent::delivery::DeliveryGate>,
    /// Listening's own ordered on/off intent (`StopReason::Heimdall`), persisted like Agent's but never part of
    /// delivery: Listening off stops capture and transcription only; the agent keeps running.
    /// Only its reason bit and generation are used; no permit is ever taken from it.
    pub listen_latch: Arc<agent::delivery::DeliveryGate>,
    // Agent/Heimdall menu intents issued by the UI callback, not yet processed.
    pub(super) menu_pending: [AtomicU64; 2],
    // Short enqueue/exit ordering only; never held during disk or helper I/O.
    pub(super) intent_acceptance: Mutex<IntentAcceptance>,
    pub(super) intent_path: PathBuf,
    pub(super) intent_writer: std::result::Result<IntentWriter, String>,
    pub tts_backend: Mutex<String>,
    pub drama3: Arc<speak::drama3::Service>,
    /// Speaking ▸ the voice: route, Phonon S, ElevenLabs (night 1022 menu).
    pub speech_voices: Arc<crate::speech_voice::Voices>,
    /// Seeing ▸ off: `look` and the screenshot tool fail with `SEEING_OFF` (bug note 2026-11-10T15-35-42). Set it
    /// through `set_screen_off`, which also keeps when it went off.
    pub screen_off: Arc<AtomicBool>,
    /// When Seeing last went off ("17:30"), or "launch" when Heimdall started with it off: said in `seeing_off_error`.
    pub(crate) seeing_off_at: Mutex<Option<String>>,
    pub(super) voices: Mutex<HashSet<String>>,
    pub buffer: Mutex<Option<Arc<Mutex<screen::ScreenBuffer>>>>,
    /// Shared with the speech gate's journal (bridge/speech_gate.rs), which writes to the same session.
    pub archive_session: Arc<Mutex<Option<PathBuf>>>,
    /// Pre-generated reply lines and the store of every generated voice clip.
    pub voice_bank: Arc<crate::voice_bank::Bank>,
    pub embeddings: Arc<heimdall_archive::embedding::Service>,
    /// Fast reading: messages waiting for Toby, and his reading-speed memory.
    pub fast_reads: crate::fast_read::Reads,
    /// When a microphone last started or stopped speaking (the bank fill waits for quiet).
    pub(super) voice_changed: Mutex<std::time::Instant>,
    /// What Heimdall said recently (agent speech, bank lines), newest last: the barge-in
    /// decision reads it, and tells Heimdall's own voice on the microphone from Toby's.
    pub(super) spoken: Mutex<VecDeque<(std::time::Instant, String)>>,
    /// The instant acknowledgement said for Toby's words through this pending turn, and its line for the wake
    /// (`[Heimdall already said: "On it." at 16:04:10]`, pipeline/ack.rs).
    pub(crate) ack_said: Mutex<Option<(u64, String)>>,
    /// Toby's turn on the microphone: agent speech waits for it to end (`hold`, night pass V1).
    pub(crate) toby: Arc<super::hold::OwnerVoice>,
    /// Agent speech jobs the barge-in cut because Toby talked over them: the agent learns what he missed.
    pub(super) cut_by_toby: Mutex<HashSet<u64>>,
    /// Lines cut that way so far, with whether he heard their start: one note for all of them once every cut job has
    /// settled (night review 20 Oct: one note per reply, not per line).
    pub(super) missed: Mutex<Vec<(String, bool)>>,
    /// Lines skipped because Toby was talking when they would have played (`hold`, night pass 1022): never said, and
    /// shown as one island line once the skipped reply is over (bug note 2026-10-26T18-35-49); one note then, or
    /// inside the wake that carries his words.
    pub(super) skipped: Mutex<Vec<String>>,
    /// The once-only wake that answers a skipped reply when no wake of Toby's carried its note (night 1022 review 1).
    pub(super) skip_retry: Arc<Mutex<SkipRetry>>,
    /// Speech jobs queued in a run Toby's address by name woke, or said with the agent's `now`: a guest's voice on a call
    /// never cuts his answer (`answer_playing`, bug note 2026-11-13T15-32-42; restored night 1128).
    pub(super) addressed_jobs: Mutex<HashSet<u64>>,
    /// A line of the skipped reply was his answer: its retry may be spoken in a call (bug notes 2026-11-04T20-52-24,
    /// 2026-11-05T00-14-40: the retry's fresh answer was held for minutes because the run's address had settled).
    pub(super) skipped_addressed: AtomicBool,
    /// The island line showing the skipped reply's lines as they are skipped (bug note 2026-11-05T02-32-37): its notice
    /// id and text, updated as more lines are skipped, until the reply is over.
    pub(crate) skipped_notice: Mutex<Option<(String, String)>>,
    /// The lines cut now were cut by a guest on the call talking, not Toby (`listened_guest_tick`): the note says so.
    pub(super) cut_by_guest: AtomicBool,
    /// Tests: Heimdall's voice counts as audible (the speaking hook is not installed in unit tests).
    #[cfg(test)]
    pub(crate) test_audible: AtomicBool,
    /// Tests: each voice level `apply_call_level` chose, oldest first (the speak crate's level is one for the process).
    #[cfg(test)]
    pub(crate) test_levels: Mutex<Vec<f32>>,
    #[cfg(test)]
    pub(crate) test_told: Mutex<Vec<String>>,
    /// Bug note 2026-12-15T02-53-07: the lines answering each task result's relay input, until it is settled
    /// (`answer_out`, `answer_end`, `answer_final`). Newest last, at most `ANSWERS_KEPT`.
    answer_lines: Mutex<std::collections::VecDeque<(String, AnswerLines)>>,
    /// Tests: each receipt given to `t3::told`, in order: (relay input, "played" | "quiet" | "unheard" | "in_flight").
    #[cfg(test)]
    pub(crate) test_receipts: Mutex<Vec<(String, &'static str)>>,
    /// The last final reply sent to the island's pull-down, with its speech jobs and its text. If those jobs are
    /// dropped unheard for a wake of his it stays there, as text he has to read (`final_dropped`; night pass 16-17 Nov:
    /// it used to be withdrawn, and that reply was neither said nor shown), like one skipped at the speaker (bug note
    /// 2026-10-26T18-35-49).
    pub(super) final_shown: Mutex<Option<(HashSet<u64>, String)>>,
    /// Final replies shown as text whose reading time has not passed (bug note 22 Oct 15:13): a reply arriving in it
    /// keeps them in the pull-down, above it, and the agent learns he probably missed them.
    pub(super) unread: Mutex<super::unread::Unread>,
    /// The agent is in a run, as the supervisor last reported (`agent_working`): a new run releases a skip latch
    /// left by an earlier one (night 1022 review 3).
    pub(super) run_active: AtomicBool,
    /// The wake sound and conversations: when Heimdall makes a sound and when it keeps quiet (speech_policy.rs).
    pub(crate) speech_policy: super::speech_policy::SpeechPolicy,
    // ---- night1130 speech-gate ----
    /// The one place that decides whether, when and what plays, and journals each play or skip once (speech_gate.rs).
    pub(crate) speech_gate: Arc<super::speech_gate::Gate>,
    // ---- end night1130 speech-gate ----
    /// Emergency mode (docs/emergency.md): the controller of the cover thread while the agent is down.
    pub emergency: Arc<crate::emergency::Emergency>,
    /// What Agent ▸ Model ▸ Claude Code subscription offers: T3's Claude models and accounts (`crate::relay_catalog`).
    pub relay_catalog: Arc<crate::relay_catalog::RelayCatalog>,
    /// Tests replace the native full-resolution grab, which would ask for Screen Recording.
    #[cfg(test)]
    pub(crate) test_grabber: Mutex<Option<screen::Grabber>>,
    /// Tests: what `screen::capture_blocker` would say (None: nothing blocks), never the real TCC or display state.
    #[cfg(test)]
    pub(crate) test_blocker: Mutex<Option<String>>,
    /// The pull-down's updates (`reply_to_island`), as tests see them.
    #[cfg(test)]
    pub(crate) test_island: Mutex<Vec<ui::UiUpdate>>,
}
/// The wake that answers a skipped reply (`Tools::after_skip`): one per skipped reply, `spent` until a line reaches
/// Toby or his words reach the agent, so a reply skipped again is told as context only (no loop of retries).
#[derive(Default)]
pub(crate) struct SkipRetry {
    /// The skipped lines waiting for Toby's pause to end; a wake carrying his words takes them first.
    pub(crate) pending: Option<Vec<String>>,
    spent: bool,
    /// The skipped reply answered his address by name: the retry carries it (`after_skip`).
    addressed: bool,
}
/// The id prefix of that wake (an `Event` notice: it starts a turn).
pub(crate) const SKIPPED_RETRY: &str = "skipped-reply";
/// Quiet needed past the end of Toby's pause (`hold::QUIET_AFTER`) before the retry wakes the agent: his own words, if
/// the decider sends them, carry the note first.
const RETRY_GRACE: std::time::Duration = std::time::Duration::from_millis(500);
/// The retry never waits longer than this for his pause: it then wakes anyway (its answer is skipped again if he is
/// still talking, and told as context). Was 300 s; Toby, 5 Nov 02:32 (bug note 2026-11-05T02-32-37): an answer minutes
/// later has no point, so it is a minute, as for a held line (`speech_policy::HELD_FOR`).
const RETRY_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);
/// Failed spoken lines in a row before the menu says Heimdall can't speak (`Tools::speech_failed`).
pub(crate) const SPEECH_FAILURES_SHOWN: u32 = 2;
/// How long that line stays after the last failure without a new one.
pub(crate) const SPEECH_FAILURE_SHOWN_FOR: std::time::Duration = std::time::Duration::from_secs(600);
/// The note for lines skipped because Toby was talking (night pass 1022, bug note 21 Oct 18:42): never said and never
/// replayed, but shown on the island as text (bug note 2026-10-26T18-35-49); the agent answers fresh.
pub(crate) fn skipped_note(lines:&[String]) -> String {
    format!("This was not said: the user was talking when it would have played, so it was shown on the island as text instead, and it will not be replayed. Answer fresh in your next turn without repeating it, folding in what still matters with their new words: {}",lines.join(" "))
}
/// The note for lines waiting out his pause that his words made stale (`drop_held_speech`): never said, but shown on
/// the island as text (night pass 16-17 Nov: a held reply was once neither said nor shown); the agent answers his
/// words fresh.
pub(crate) fn dropped_note(lines:&[String]) -> String {
    format!("This was not said: the user's words came while waiting for a pause, so it was shown on the island as text instead, and it will not be replayed. Answer fresh in your next turn without repeating it, folding in what still matters with their new words: {}",lines.join(" "))
}
impl Tools {
    /// Bug note 2026-12-15T02-53-07 (review of the first fix): the relay's `speak` call with `text` is made in the turn
    /// that answers exactly one task result, relay input `input` (`emergency::speaking_result`): its line is that
    /// result's reply, and how it ends counts for it as the final answer's does.
    /// Review of the second fix: named by the call itself, `permit` (the scoped MCP call's delivery permit, which the
    /// host's `speak` of that same call gets: `agent::mcp`'s `scoped_answer`), never by its words alone, so another call
    /// with the same words is never this one.
    pub(crate) fn speak_answers(permit: &agent::delivery::DeliveryPermit, text: &str, input: &str) {
        let call = permit as *const _ as usize;
        let mut kept = SPEAK_ANSWERS.lock().unwrap_or_else(|e| e.into_inner());
        kept.retain(|(c, _, _, _)| *c != call);
        kept.push((call, text.to_owned(), input.to_owned(), agent::now_ms()));
        let over = kept.len().saturating_sub(16);
        kept.drain(..over);
    }
    /// A `speak` call with `permit` begins: nothing an earlier call with the same permit's address left names it.
    pub(crate) fn speak_answers_clear(permit: &agent::delivery::DeliveryPermit) {
        let call = permit as *const _ as usize;
        SPEAK_ANSWERS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(c, _, _, _)| *c != call);
    }
    /// The relay input the `speak` call with `permit` and `text` answers, if the relay's tools named one for that call
    /// (`speak_answers`): taken once.
    pub(crate) fn take_speak_answers(permit: &agent::delivery::DeliveryPermit, text: &str) -> Option<String> {
        let call = permit as *const _ as usize;
        let now = agent::now_ms();
        let mut kept = SPEAK_ANSWERS.lock().unwrap_or_else(|e| e.into_inner());
        kept.retain(|(_, _, _, at)| now.saturating_sub(*at) <= SPEAK_ANSWERS_MS);
        let i = kept.iter().position(|(c, t, _, _)| *c == call && t == text)?;
        Some(kept.remove(i).2)
    }
    /// The relay input a `speak` call with `text` was named for, whatever its call (tests: the host is not `Tools`).
    #[cfg(test)]
    pub(crate) fn test_take_speak_answers(text: &str) -> Option<String> {
        let mut kept = SPEAK_ANSWERS.lock().unwrap_or_else(|e| e.into_inner());
        let i = kept.iter().position(|(_, t, _, _)| t == text)?;
        Some(kept.remove(i).2)
    }
    /// Bug note 2026-12-15T02-53-07: runs `f` (the relay's reply passed on, `emergency`) as the final answer to `input`,
    /// the relay input of one task result (`t3::told::delivery_key`), or to none. That answer's silence, and how its
    /// speech ends, settle that result and nothing else (`answer_final`, `answer_end`).
    /// Bug note 2026-12-15T02-53-07 (integrated review): runs `f`, the saying of a line that answers a task result and
    /// was counted on its way when it was held outside the speech gate (Loki's hold, `answer_out`): its end is that
    /// hold's end (`Host::say_as` takes it as `counted`).
    pub(crate) fn with_line_out<T>(f: impl FnOnce() -> T) -> T {
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) { LINE_OUT.with(|o| o.set(self.0)); }
        }
        let _restore = Restore(LINE_OUT.with(|o| o.replace(true)));
        f()
    }
    /// Review of the second fix: runs `f` (the relay's answer passed on, `emergency`) knowing its turn spoke `n` lines
    /// after the result came in. More than were linked to the result (`AnswerLines::linked`): one of them may have
    /// answered it, so a silent answer is no miss, only unconfirmed (`answer_final`).
    pub(crate) fn with_turn_speaks<T>(n: usize, f: impl FnOnce() -> T) -> T {
        struct Restore(usize);
        impl Drop for Restore {
            fn drop(&mut self) { TURN_SPEAKS.with(|o| o.set(self.0)); }
        }
        let _restore = Restore(TURN_SPEAKS.with(|o| o.replace(n)));
        f()
    }
    /// Whether the line being said now was counted on its way already (`with_line_out`).
    pub(crate) fn line_out_now() -> bool {
        LINE_OUT.with(|o| o.get())
    }
    pub(crate) fn with_reply_input<T>(input: Option<&str>, f: impl FnOnce() -> T) -> T {
        struct Restore(Option<String>);
        impl Drop for Restore {
            fn drop(&mut self) { REPLY_INPUT.with(|i| *i.borrow_mut() = self.0.take()); }
        }
        let _restore = Restore(REPLY_INPUT.with(|i| i.replace(input.map(str::to_owned))));
        f()
    }
    pub(crate) fn with_setup_reply<T>(route: Option<SetupOrigin>, f: impl FnOnce() -> T) -> T {
        struct Restore(Option<SetupOrigin>);
        impl Drop for Restore {
            fn drop(&mut self) { SETUP_REPLY.set(self.0.take()); }
        }
        let _restore = Restore(SETUP_REPLY.replace(route));
        f()
    }

    pub(crate) fn setup_reply(&self) -> Option<(u64, u64, String)> {
        let route = self.emergency.setup_route()?;
        self.setup_playback.lock().unwrap().reply(&route, self.agent_route_epoch.load(Ordering::Acquire))
    }

    pub(crate) fn write_setup_playback(&self, facts: &mut crate::setup_cli::Facts) {
        let Some(route) = self.emergency.setup_route() else { return };
        self.setup_playback.lock().unwrap().write_facts(facts, &route, self.agent_route_epoch.load(Ordering::Acquire));
    }

    pub(crate) fn persist_send_context(&self, context: &decide::send::Conversation) -> Result<()> {
        if let Some(session) = self.archive_session.lock().unwrap().as_ref() {
            crate::index::live_event(session, "send_context", "heimdall", &[], capture::host_now_ns(), serde_json::to_value(context)?)?;
        }
        Ok(())
    }
    /// Recover through the archive API, including compacted sessions.
    pub(crate) fn restore_send_context(&self) -> Result<()> {
        let root = self.reload_data.join("archive");
        if !heimdall_archive::store::exists(&root) { return Ok(()); }
        if let Some(record)=heimdall_archive::View::latest_send_context(&root)? {
            let mut context=serde_json::from_value::<decide::send::Conversation>(record.payload)?;
            context.finished_ns=context.finished_ns.and_then(|at| {
                let end_wall=record.wall_ns.checked_sub(record.host_ns.checked_sub(at)?)?;
                let ago=heimdall_archive::wall_ns().checked_sub(end_wall)?;
                (ago<=decide::send::FOLLOW_UP_NS).then(||capture::host_now_ns().saturating_sub(ago))
            });
            context.start_clock_epoch();
            *self.send_context.lock().unwrap()=context;
        }
        Ok(())
    }
    pub(super) fn typed_context(&self,text:&str,through:u64,at:u64)->Result<()> {
        let snapshot={
            let mut context=self.send_context.lock().unwrap();
            // A push-to-talk turn from the phone (remote.rs) is his words said there, not typed.
            match crate::remote::said_on_phone(text) {
                Some(said)=>context.append_at(&crate::remote::phone_speaker(),said,false,at),
                None=>context.append_at("User (typed)",text,false,at),
            };
            context.sent(through);
            self.persist_send_context(&context)?;
            context.snapshot()
        };
        if let Some(session)=self.archive_session.lock().unwrap().as_ref() {
            crate::index::live_event(session,"send_decision","typed",&[],capture::host_now_ns(),json!({
                "schema":1,"trigger":"typed","outcome":"send","context":snapshot.turns,"pending":snapshot.pending,
                "prompt":null,"input_tokens":null,"probabilities":null,"latency_ms":0.,"audio":null,
                "inference":"bypassed: typed messages send immediately"}))?;
        }
        Ok(())
    }
    /// MCP reload_me queues this action and returns immediately; the calling tool
    /// must finish before the supervisor replaces its process and MCP runtime.
    pub fn reload(&self, reason: impl Into<String>, permit:&agent::delivery::DeliveryPermit) -> Result<()> {
        permit.check()?;
        let tx=self.agent_commands.lock().unwrap().as_ref().context("Agent supervisor is not running")?.clone();
        let reason=self.persist_reload(reason.into(),permit)?;
        tx.send(Command::Reload {reason,abort:false,permit:Some(permit.clone())}).map_err(|_|anyhow::anyhow!("Agent supervisor stopped"))
    }

    /// UI admission happens before the pipeline queue and any actor preparation.
    /// His typed message shows at once, in the Agent window and the pulled-down notch, before the supervisor takes it
    /// (bug note 2026-11-01T00-20-27); a send refused here or later marks it not sent.
    pub fn window_action(&self,action:ui::AgentWindowAction)->Result<()> {
        // ---- hands (re-review R1): typed on this Mac is his line; an edit of an older one is none ----
        #[cfg(feature = "t3native")]
        match &action {
            ui::AgentWindowAction::Send { text, .. } => self.hand_ask.lock().unwrap().typed(text, capture::host_now_ns()),
            ui::AgentWindowAction::EditAndResend { .. } => self.hand_line_elsewhere(),
            _ => {}
        }
        // ---- end hands ----
        match action {
            // Typed at the Mac: a phone turn still open is over (remote.rs `mac_turn_started`).
            ui::AgentWindowAction::Send{text,steer} if validate_message(&text).is_ok() => { let echo=uuid::Uuid::new_v4().to_string(); crate::remote::mac_turn_started_via(crate::remote::MacVia::Typed); crate::remote::mac_turn_delivery(&echo); self.send_typed(text,steer,echo) },
            action=>{
                let permit=self.agent_enabled.permit()?;
                self.enqueue_agent_action(Command::Scoped{command:Box::new(window_command(action)),permit})
            }
        }
    }
    /// Toby's typed message under delivery id `echo` (the bubble's id, and the agent's delivery key): the phone
    /// endpoint names it first, so it can follow that delivery to the agent (remote.rs `phone_turn_delivery`).
    pub(crate) fn send_typed(&self,text:String,steer:bool,echo:String)->Result<()> {
        // Loki's private mode: a typed message goes to the side on air; Heimdall never sees it.
        // A typed return ("back to Heimdall") switches back as the spoken one does; an address with more words then goes
        // on to Heimdall here. A line his session can't take says so on the island.
        #[cfg(not(feature = "public"))]
        if let Some(l)=crate::loki::get().filter(|l|l.private()) {
            let assistant=decide::names::current().assistant.clone();
            match l.route(&assistant,&text) {
                crate::loki::route::Route::ToHeimdall{forward} => {
                    if l.to_heimdall("switch")? {
                        self.speech_policy.mode_cue(false);
                        self.window_update(ui::UiUpdate::Health(ui::HealthCue::Notice{part:ui::Part::Agent,label:assistant}));
                    }
                    crate::loki::notch::push();
                    if !forward { return Ok(()); }
                }
                _ => {
                    if !l.typed(&text) { self.window_update(ui::UiUpdate::Health(ui::HealthCue::Notice{part:ui::Part::Agent,label:crate::loki::NOT_HEARD.into()})); }
                    return Ok(());
                }
            }
        }
        let permit=self.agent_enabled.permit()?;
        validate_message(&text)?;
        self.window_update(typed_echo(&echo,&text,Echo::Pending));
        crate::chat_history::typed_pending(&echo,&text);
        let queued=self.enqueue_agent_action(Command::Scoped{command:Box::new(Command::Typed{text:text.clone(),steer,echo:echo.clone()}),permit});
        if queued.is_err() {self.window_update(typed_echo(&echo,&text,Echo::Failed));crate::chat_history::typed_failed(&echo);}
        queued
    }
    /// Attachment v1 (remote/attachments.rs): a phone turn with files, as a notch drop alone goes (`Command::Dropped`,
    /// typed as his, its images attached), under the phone turn's delivery id `echo`, at once. Never the drop hold, never
    /// Loki's side (it takes words only) and never a worker: Heimdall's own agent, the relay.
    ///
    /// Ok only once the supervisor answered that the spool holds the delivery under `echo`, or the model has it
    /// (bridge/phone_drop.rs): queued into the channel alone is not sent. At most `PHONE_DROP_WAIT`. An error is a
    /// definite refusal (nothing went; `delivery_refused`) or `DeliveryUncertain` (it may have gone: never resend).
    pub(crate) fn send_phone_drop(&self,text:String,images:Vec<Attachment>,echo:String)->Result<()> {
        self.send_phone_drop_within(text,images,echo,PHONE_DROP_WAIT)
    }
    pub(super) fn send_phone_drop_within(&self,text:String,images:Vec<Attachment>,echo:String,wait:std::time::Duration)->Result<()> {
        let permit=self.agent_enabled.permit()?;
        validate_message(&text)?;
        let (ack,answer)=phone_drop_ack();
        self.enqueue_agent_action(Command::Scoped{command:Box::new(Command::PhoneDrop{text,images,echo,ack}),permit})?;
        answer.wait(wait)
    }
    /// An Agent window update from outside the supervisor (the UI's own thread).
    fn window_update(&self,update:ui::UiUpdate) {
        #[cfg(test)] self.test_island.lock().unwrap().push(update.clone());
        if let Some(u)=*self.notice_ui.lock().unwrap(){u.send(update);}
    }
    pub fn notice_action(&self,action:ui::agent_notice::AgentNoticeAction)->Result<()> {
        #[cfg(feature = "t3native")]
        if matches!(action, ui::agent_notice::AgentNoticeAction::Answer { .. }) { self.hand_line_elsewhere(); } // hands (re-review R1)
        let permit=self.agent_enabled.permit()?;
        self.enqueue_agent_action(Command::NoticeAction{action,permit})
    }
    pub(super) fn enqueue_agent_action(&self,command:Command)->Result<()> {
        self.agent_commands.lock().unwrap().as_ref().context("Agent supervisor is not running")?.send(command).map_err(|_|anyhow::anyhow!("Agent supervisor stopped"))
    }
    pub(super) fn persist_reload(&self,reason:String,permit:&agent::delivery::DeliveryPermit)->Result<String> {
        let _serial=self.reload_intents.lock().unwrap();permit.check()?;
        let mut reasons=pending_reload(&self.reload_data,&self.agent_enabled)?.map(|p|p.reason.split("; also requested ").map(str::to_owned).collect::<Vec<_>>()).unwrap_or_default();
        for reason in reason.split("; also requested "){if !reasons.iter().any(|r|r==reason){reasons.push(reason.into());}}
        let reason=reasons.join("; also requested ");
        permit.with(|| agent::runtime::atomic_write(&self.reload_data.join("agent/pending-reload.json"),&serde_json::to_vec(&PendingReload::accepted(reason.clone(),permit.generation()))?))?;
        Ok(reason)
    }
    pub fn notice(&self,id:impl Into<String>,text:impl Into<String>,permit:&agent::delivery::DeliveryPermit)->Result<()> {
        permit.check()?;
        let tx=self.agent_commands.lock().unwrap().as_ref().context("Agent supervisor is not running")?.clone();
        notice_to(&tx,id.into(),text.into(),permit)
    }
    /// Emergency mode's island line (`crate::emergency::AppSide`).
    pub(crate) fn emergency_cue(&self,cue:ui::HealthCue){
        #[cfg(test)] self.test_island.lock().unwrap().push(ui::UiUpdate::Health(cue.clone()));
        if let Some(u)=*self.notice_ui.lock().unwrap(){u.send(ui::UiUpdate::Health(cue));}
    }
    /// One island notice from the supervisor about the agent itself (the compaction fallback, bug note 2026-10-28T19-41-00).
    pub(crate) fn agent_notice(&self,label:String){self.emergency_cue(ui::HealthCue::Notice{part:ui::Part::Agent,label});}
    /// One line in Heimdall's voice ("I'm back."), on the path every reply takes.
    pub(crate) fn emergency_say(&self,text:&str)->Result<()>{
        let permit=self.agent_enabled.permit()?;
        self.mcp_actions.speak(self,text,"en",&format!("emergency-say:{}",uuid::Uuid::new_v4()),&permit).map(|_|())
    }
    /// Context in the agent's conversation through the outbox (durable, delivered by the heartbeat; never a turn).
    /// With Agent off (the relay's last `end` after a stand-down) it waits in a private file for the next start
    /// (`emergency_flush_records`; review 27 Oct: it was only logged).
    pub(crate) fn emergency_record(&self,id:&str,text:&str)->Result<()>{
        let permit=match self.agent_enabled.permit(){
            Ok(p)=>p,
            Err(_)=>{
                let dir=self.reload_data.join(agent::emergency::DIR);
                std::fs::create_dir_all(&dir)?;
                use std::io::Write;use std::os::unix::fs::OpenOptionsExt;
                let mut f=std::fs::OpenOptions::new().append(true).create(true).mode(0o600).open(dir.join("pending-records.jsonl"))?;
                return Ok(writeln!(f,"{}",json!({"id":id,"text":text}))?);
            }
        };
        self.mcp_actions.actions.as_ref().map_err(|e|anyhow::anyhow!(e.clone()))?.enqueue(id,text,&permit)
    }
    /// Records that waited for Agent on go into the conversation now.
    pub(crate) fn emergency_flush_records(&self){
        let path=self.reload_data.join(agent::emergency::DIR).join("pending-records.jsonl");
        let Ok(body)=std::fs::read_to_string(&path) else {return};
        let _=std::fs::remove_file(&path);
        for line in body.lines() {
            let Ok(v)=serde_json::from_str::<Value>(line) else {continue};
            if let (Some(id),Some(text))=(v["id"].as_str(),v["text"].as_str()) { if let Err(e)=self.emergency_record(id,text){eprintln!("emergency: a waiting record was not kept: {e:#}");} }
        }
    }
    /// The relay's island updates: the notch indicator, the send arrow (`crate::emergency::AppSide`).
    pub(crate) fn emergency_ui(&self,update:ui::UiUpdate){
        #[cfg(test)] self.test_island.lock().unwrap().push(update.clone());
        // ---- t3native: journal ---- an emergency card as shown (integrator wiring 5).
        #[cfg(feature = "relay-only")] crate::diagnostics::journal_shown(&update);
        if let Some(u)=*self.notice_ui.lock().unwrap(){u.send(update);}
    }
    /// T3's Claude models and accounts asked again; the menu and the `settings` tool get them (`crate::relay_catalog`).
    pub(crate) fn refresh_relay_catalog(&self){
        let ui=*self.notice_ui.lock().unwrap();
        self.relay_catalog.refresh(move|update|{if let Some(u)=ui{u.send(update);}});
    }
    /// A model selector submenu opened or a harness disclosure uncollapsed: refresh T3's catalog (and trigger a
    /// best-effort OpenCode 2 reload followed by another T3 refresh when OpenCode is involved) or force-refresh the
    /// named API provider.
    pub(crate) fn refresh_harness_models(&self, provider: &str) {
        let instances = crate::background_call::t3::instances();
        let plan = harness_refresh_plan(provider, &instances);
        if plan.t3 {
            self.emergency.refresh_relay_models();
            self.refresh_relay_catalog();
        }
        if plan.reload_opencode {
            let emergency = self.emergency.clone();
            let relay_catalog = self.relay_catalog.clone();
            let ui = *self.notice_ui.lock().unwrap();
            crate::custom_opencode::reload_opencode_and_then(move || {
                emergency.refresh_relay_models();
                relay_catalog.refresh(move |update| { if let Some(u) = ui { u.send(update); } });
            });
        }
        if plan.api && crate::api_providers::starts_providers() {
            self.api.refresh_provider(provider);
        }
    }
    /// A relay run works or every one ended: the agent shows Working like a Pi turn (the supervisor republishes it).
    pub(crate) fn emergency_working(&self,on:bool){
        crate::emergency::RELAY_WORKING.store(on,Ordering::Release);
        if let Err(e)=self.agent_working(on){eprintln!("emergency: working state not kept: {e:#}");}
        // A relay run settles like a Pi turn (bug note 2026-10-27T20-20-25): the reply window, Toby's address and the
        // skip latch end with it, so the next run's speech is judged, held and cut the same way.
        if !on{self.replies.lock().unwrap().settled();self.speech_policy.run_settled();}
        let _=self.enqueue_agent_action(Command::RelayState);
    }
    /// The T3 work Heimdall follows, one line each, for the relay's context file.
    pub(crate) fn emergency_tasks(&self)->Option<String>{
        let workers=self.mcp_actions.workers.lock().unwrap().clone()?;
        // Bug note 2026-11-14T09-16-42: each task line says what Toby already heard of it, and the replies he heard today
        // follow, so the relay that takes over never tells him the same news twice.
        let tasks=workers.restart_notice(true).ok().flatten();
        let told=workers.told_summary(agent::now_ms()).unwrap_or_else(|e|{eprintln!("emergency: told list unreadable: {e:#}");None});
        match (tasks,told) {(None,None)=>None,(Some(t),None)=>Some(t),(None,Some(h))=>Some(h),(Some(t),Some(h))=>Some(format!("{t}\n\n{h}"))}
    }
    /// A menu action Toby chose on a recovery card ("Stay on …", `emergency::Side::keep_relay`), applied as his own
    /// click; nothing calls it to switch the agent by itself (30 Oct 01:2x).
    pub(crate) fn emergency_select(&self,action:ui::UiAction){
        match self.mcp_actions.menu.lock().unwrap().clone() { Some(menu)=>menu(action), None=>eprintln!("emergency: the menu is not attached; the choice is not applied") }
    }
    /// The supervisor ends the hold and starts the agent's turn with `back`.
    pub(crate) fn emergency_release(&self,back:Option<String>){
        if let Err(e)=self.enqueue_agent_action(Command::EmergencyRelease{back}){eprintln!("emergency: release not sent: {e:#}");}
    }
    /// Toby's pick on a suggestion card (suggest.rs): a notice that wakes the agent (`NoticeKind::classify`: an answer).
    pub fn notice_pick(&self,id:String,text:String)->Result<()> {
        let permit=self.agent_enabled.permit()?;
        self.notice(id,text,&permit)
    }

    pub fn new(models: &Path, data: &Path) -> Self {
        let agent_enabled = Arc::new(agent::delivery::DeliveryGate::new(true));
        let listen_latch = Arc::new(agent::delivery::DeliveryGate::new(true));
        let intent_path = data.join("stop-intent.json");
        let intent_writer = IntentWriter::new(intent_path.clone(), agent_enabled.clone(), listen_latch.clone()).map_err(|e| format!("{e:#}"));
        // ---- night1130 speech-gate: the journal writes to the archive session, once one is attached ----
        let archive_session: Arc<Mutex<Option<PathBuf>>> = Default::default();
        let speech_gate = Arc::new(super::speech_gate::Gate::new(archive_session.clone()));
        let drama_assets = crate::speech_voice::personal_root(models, "drama3")
            .map(|root| root.join("drama3")).unwrap_or_else(|| PathBuf::from("/dev/null/disabled"));
        let drama3=speak::drama3::Service::new(drama_assets);
        // Quoted voices (personal edition, docs/personal/quoted-voices.md): <data>/voices/<name>/<mood>.*
        drama3.set_voice_data(&data);
        // The memory line (bug note 2026-11-03T22-38-44): over 105 GB in use with a job's declared need, Jarvis gives
        // way to Phonon S; tests never read this Mac's memory.
        if !cfg!(test) { drama3.set_memory_gate(speak::memory_line::Gate::native(data)); }
        // arsenal-yield (bug note 2026-11-09T12-43-19): red for Arsenal while Jarvis generates (docs/personal/arsenal-yield.md).
        if !cfg!(test) { speak::compute_flag::install(speak::compute_flag::Flag::start(data)); }
        // Jarvis's Rust scheduler counts its lead in Toby's listening time (review 1 Nov: 160 % read as 1x).
        let voice_speed=Arc::new(AtomicU16::new(crate::settings::DEFAULT_VOICE_SPEED_PERCENT));
        drama3.set_pace(voice_speed.clone());
        if let Err(error)=crate::drama3_verify::install(&drama3,models.join("parakeet-ultra")) {eprintln!("Speech verifier unavailable: {error:#}");}
        // arsenal-yield: the indexer's model, shared with the yield watcher, which unloads it when Arsenal asks for room.
        let embeddings=Arc::new(heimdall_archive::embedding::Service::with_state(models, Some(data.join("embedding"))));
        if !cfg!(test) { crate::arsenal_yield::start(data, drama3.clone(), embeddings.clone()); }
        // Memory search: the reranker starts on the first search that needs it; the vector copy loads in the background
        // (from its side file in well under a second, or about 5 s the first time it is built; docs/chunk-index.md).
        if !cfg!(test) {
            heimdall_archive::rerank::install_with_state(models, Some(data.join("rerank")));
            crate::index::warm_vector_copy(data.join("archive"));
        }
        Self {
            engine_signal: Arc::new(AtomicU8::new(0)),
            engine_loading: AtomicBool::new(false),
            agent_route_epoch: Default::default(),
            agent_commands: Mutex::new(None),
            api: crate::api_providers::Hub::new(None, data.into(), Default::default()),
            send_context: Mutex::new(Default::default()),
            #[cfg(feature = "t3native")]
            hand_ask: Mutex::new(Default::default()),
            setup_playback: Default::default(),
            speech_text: Mutex::new(HashMap::new()),
            speech_runs: Mutex::new(HashMap::new()),
            persona_jobs: Mutex::new(HashMap::new()),
            loki_jobs: Mutex::new(HashSet::new()),
            unheard_by_mode: Mutex::new(Default::default()),
            replies: Mutex::new(Default::default()),
            reload_data: data.into(),
            reload_intents: Mutex::new(()),
            mcp_actions: crate::mcp_actions::Host::new(data),
            pending_questions: Mutex::new(HashMap::new()),
            card_clicks: Mutex::new(Vec::new()),
            card_speech: Mutex::new(Default::default()),
            notice_ui: Mutex::new(None),
            notice_actions_available: AtomicBool::new(ui::agent_notice::ACTIONS_RENDERED),
            watcher_running: AtomicBool::new(false),
            queue: Mutex::new(None),
            sample_queue: Mutex::new(None),
            sample_hold: Arc::new(Mutex::new(None)),
            sample_generation: Arc::new(AtomicU64::new(0)),
            voice_previews: super::voice_preview::Previews::new(data),
            speech_voices: Arc::new(crate::speech_voice::Voices::new(models)),
            voice_speed,
            enabled: AtomicBool::new(true),
            speech_status: Mutex::new(None),
            speech_failures: Mutex::new((0, None)),
            archive_floor: Arc::new(AtomicU64::new(10 * 1024 * 1024 * 1024)),
            agent_enabled,
            listen_latch,
            menu_pending: [AtomicU64::new(0), AtomicU64::new(0)],
            intent_acceptance: Mutex::new(IntentAcceptance::default()),
            intent_path,
            intent_writer,
            tts_backend: Mutex::new("auto".into()),
            drama3,
            screen_off: Arc::new(AtomicBool::new(false)),
            seeing_off_at: Mutex::new(None),
            voices: Mutex::new(HashSet::new()),
            buffer: Mutex::new(None),
            archive_session: archive_session.clone(),
            voice_bank: Arc::new(crate::voice_bank::Bank::new(&data.join("archive"), &models.join("decide"))),
            embeddings: embeddings.clone(),
            fast_reads: crate::fast_read::Reads::new(data),
            voice_changed: Mutex::new(std::time::Instant::now()),
            spoken: Mutex::new(VecDeque::new()),
            ack_said: Mutex::new(None),
            toby: Default::default(),
            cut_by_toby: Mutex::new(HashSet::new()),
            missed: Mutex::new(Vec::new()),
            skipped: Mutex::new(Vec::new()),
            skip_retry: Default::default(),
            addressed_jobs: Default::default(),
            skipped_addressed: AtomicBool::new(false),
            skipped_notice: Mutex::new(None),
            cut_by_guest: AtomicBool::new(false),
            #[cfg(test)]
            test_audible: AtomicBool::new(false),
            #[cfg(test)]
            test_levels: Mutex::new(Vec::new()),
            #[cfg(test)]
            test_told: Mutex::new(vec![]),
            answer_lines: Mutex::new(Default::default()),
            #[cfg(test)]
            test_receipts: Mutex::new(vec![]),
            final_shown: Mutex::new(None),
            unread: Mutex::new(Default::default()),
            run_active: AtomicBool::new(false),
            speech_policy: super::speech_policy::SpeechPolicy::with_journal(speech_gate.journal.clone()),
            speech_gate,
            emergency: crate::emergency::Emergency::new(data, crate::emergency::Emergency::cli_for(data), crate::emergency::docs_path()),
            relay_catalog: Default::default(),
            #[cfg(test)]
            test_grabber: Mutex::new(None),
            #[cfg(test)]
            test_blocker: Mutex::new(None),
            #[cfg(test)]
            test_island: Mutex::new(Vec::new()),
        }
    }
    pub(super) fn show_question(&self, question: &agent::actions::Question, permit: &agent::delivery::DeliveryPermit) -> Result<()> {
        permit.check()?;
        anyhow::ensure!(self.notice_actions_available.load(Ordering::Acquire), "UI_UNAVAILABLE: question buttons are not rendered yet");
        let ui = self.notice_ui.lock().unwrap().context("UI_UNAVAILABLE: island is unavailable")?;
        let asked = question.questions.iter().map(|i| i.question.as_str()).collect::<Vec<_>>().join(" ");
        let title = question.questions.first().map(|i| i.question.clone()).unwrap_or_default();
        // ---- t3native: journal ---- the question card as shown, every question and option (integrator wiring 5).
        #[cfg(feature = "relay-only")]
        heimdall_journal::hook::shown(&question.id, "question", &asked, serde_json::json!({"questions": question.questions, "expires_ms": question.expires_ms}));
        permit.with(|| {
            self.pending_questions.lock().unwrap().insert(question.id.clone(), OpenQuestion {
                permit: permit.clone(),
                question: asked.clone(),
                shown_ns: capture::host_now_ns(),
                items: question.questions.clone(),
                expires_ms: question.expires_ms,
                picks: Vec::new(),
            });
            ui.send(ui::UiUpdate::AgentNotice(ui::agent_notice::AgentNotice {
                action: Some(ui::agent_notice::NoticeAction::Ask {
                    request_id: question.id.clone(),
                    questions: question.questions.iter().map(crate::mcp_actions::island_question).collect(),
                    expires_ms: question.expires_ms,
                    countdown: false,
                }),
                ..ui::agent_notice::AgentNotice::line(question.id.clone(), title.clone(), ui::agent_notice::NoticeKind::Info)
            })); Ok(())
        })
    }
    /// An update for the notch that is not an agent `ask` (a bound thread's open request, islands/binding.rs).
    pub(crate) fn send_notch(&self, update: ui::UiUpdate) {
        if let Some(ui) = *self.notice_ui.lock().unwrap() { ui.send(update) }
    }
    pub(super) fn clear_questions(&self) {
        let ids:Vec<_>=self.pending_questions.lock().unwrap().drain().map(|(id,_)|id).collect();
        self.card_clicks.lock().unwrap().clear();
        self.card_speech.lock().unwrap().clear();
        if let Ok(actions)=&self.mcp_actions.actions { for id in ids { if let Err(e)=actions.cancel_question(&id){eprintln!("Could not retire question receipt: {e}");} } }
        if let Some(ui) = *self.notice_ui.lock().unwrap() { ui.send(ui::UiUpdate::ClearAgentNotices); }
        // The cleared notch lost the bound threads' open requests too: the next sync shows them again (R1).
        if let Some(host) = crate::islands::host() { host.bindings.forget_questions(); }
        self.fast_reads.withdraw_all();
    }
    /// Toby completed card `id`: one answer per question (a click on a single-question card, or Send). A card of a
    /// bound thread (`t3:` id) goes back to T3 (islands/binding.rs); an `ask` card is committed once in the ledger.
    /// Toby dismissed open question `id` (the x or Esc): the agent gets "dismissed" as it would an answer, through the
    /// same close as his spoken `ask_close`. A T3 card closes on the island only: T3 has no dismiss to send.
    pub(super) fn dismiss_question(&self, id: &str) {
        if crate::islands::binding::parse_card_id(id).is_some() {
            return;
        }
        let Some(open) = self.pending_questions.lock().unwrap().remove(id) else { return };
        let Ok(actions) = self.mcp_actions.actions.as_ref() else { return };
        match actions.close(id, "dismissed", &open.permit) {
            Ok(_) => eprintln!("Question {id} dismissed by the user"),
            Err(e) => eprintln!("Question {id} not dismissed: {e:#}"),
        }
    }
    /// `by_hand`: the picks Toby's own pointer clicked (`ui::island::click_source`); only these write a grant.
    pub(super) fn answer_question(&self, id: &str, answers: &[ui::agent_notice::QuestionAnswer], by_hand: &[ui::agent_notice::QuestionAnswer]) -> Result<()> {
        if let Some((island, request)) = crate::islands::binding::parse_card_id(id) {
            let host = crate::islands::host().context("ISLANDS_UNAVAILABLE: the thread bindings are not running")?;
            let picks = answers.iter().map(|a| crate::islands::binding::Pick { question_id: a.question_id.clone(), labels: a.labels.clone(), other: a.other.clone() }).collect();
            host.t3_job(crate::islands::binding::Job::Answer { island, request, picks });
            return Ok(());
        }
        let choice = answer_summary(answers);
        let Some(open) = self.pending_questions.lock().unwrap().remove(id) else {
            let state = self.mcp_actions.actions.as_ref().ok().and_then(|a| a.state(id).ok());
            // His voice closed it first (questions.rs): the click is dropped, never a second answer.
            if state.as_deref() == Some("closed") {
                self.click_dropped(id, &choice);
                return Ok(());
            }
            // Already answered (a click racing a voice commit, or a second Send): the first answer stands (R16).
            if state.as_deref() == Some("answered") {
                eprintln!("Question {id} is already answered; {choice:?} is not sent again");
                return Ok(());
            }
            anyhow::bail!("ASK_NOT_FOUND: question is no longer active; ask again");
        };
        let permit = open.permit.clone();
        if let Err(e)=permit.check() {if let Ok(actions)=&self.mcp_actions.actions {actions.cancel_question(id)?;}return Err(e);}
        let clicked_ns = capture::host_now_ns();
        let ledger: Vec<agent::actions::AskAnswer> = answers.iter().map(crate::mcp_actions::ask_answer).collect();
        let outcome = match self.mcp_actions.answer_card(id, &ledger, &permit) {
            Err(e) if self.answered_despite(id, &e) => Ok(agent::actions::Clicked::Delivered),
            other => other,
        };
        match outcome {
            Err(e) => {
                if permit.check().is_ok() {if let Ok(actions)=&self.mcp_actions.actions {if actions.state(id).is_ok_and(|s|s=="shown"){self.pending_questions.lock().unwrap().insert(id.into(),open);}}}
                return Err(e);
            }
            Ok(agent::actions::Clicked::ClosedByVoice) => { self.click_dropped(id, &choice); return Ok(()); }
            Ok(agent::actions::Clicked::AlreadyAnswered) => return Ok(()),
            Ok(agent::actions::Clicked::Delivered) => {
                let by_hand: Vec<agent::actions::AskAnswer> = by_hand.iter().map(crate::mcp_actions::ask_answer).collect();
                self.write_grants(id, &open.items, &ledger, &by_hand);
                let mut clicks = self.card_clicks.lock().unwrap();
                clicks.retain(|c| clicked_ns.saturating_sub(c.at_ns) < super::questions::CLICK_MEMORY_NS);
                clicks.push(super::questions::CardClick { id: id.into(), question: open.question, choice: choice.clone(), shown_ns: open.shown_ns, at_ns: clicked_ns });
            }
        }
        if let Some(ui) = *self.notice_ui.lock().unwrap() { notice_outcome(ui,id.into(),ui::agent_notice::NoticeOutcome::Answered { choice }); ui.send(ui::UiUpdate::DismissAgentNotice(id.into())); }
        Ok(())
    }
    /// Toby's click on options that carry a grant (`agent::actions::AskGrant`): the deny-list hook lets exactly what they
    /// name through for 30 minutes (`heimdall_emergency::grants`, bug notes 2026-11-03T23-04-19 and
    /// 2026-11-03T18-04-11). Only this click path writes one, and only for options his own pointer clicked (`by_hand`);
    /// a spoken choice (`commit_voice_choice`), a key, an accessibility press or another process's event never does.
    fn write_grants(&self, id: &str, items: &[agent::actions::AskItem], answers: &[agent::actions::AskAnswer], by_hand: &[agent::actions::AskAnswer]) {
        let grants = agent::actions::card_grants(items, answers, by_hand);
        for (question, label, _) in agent::actions::card_grants(items, answers, answers) {
            if !grants.iter().any(|(q, l, _)| *q == question && *l == label) {
                eprintln!("Question {id}: {label:?} was picked, but not by the user's own click (a key, their voice, an accessibility press or another process's event): it grants nothing");
            }
        }
        if grants.is_empty() { return; }
        let Some(user) = std::env::var_os("HOME").map(std::path::PathBuf::from) else { return };
        let vault = heimdall_home::home_dir();
        for (question, label, g) in grants {
            // Signed like the rest; a keychain grant (bug note 2026-11-04T23-01-22) is checked new again at the click.
            // ---- night1201 system ---- a launch agent's grant holds for the thread the card named, else the relay's
            // own (bug note 2026-11-30T15-01-46); the transcript prune once or daily (2026-11-30T13-19-30).
            let relay = heimdall_emergency::relay_thread(&self.reload_data);
            // Review of fa3ed5fb3: a privacy reset holds for the thread the card named too, else the relay's own; each
            // part on its own (second review of ba387d292: a launch agent naming no thread was bound to the reset's).
            let thread = match g.session(relay) {
                Ok(t) => t,
                Err(e) => { eprintln!("Question {id}: the grant on {label:?} was not written: {e}"); continue; }
            };
            let extra = heimdall_emergency::grants::Extra {
                delete: &g.delete, login_items: &g.login_items, keychain: g.keychain.as_deref(),
                launch_agent: g.launch_agent.as_ref().map(|a| (a.label.as_str(), a.plist.as_str())),
                thread: thread.as_deref(), uid: None,
                prune: g.prune_transcripts.is_some(), prune_daily: g.prune_transcripts.as_deref() == Some("daily"),
                tcc_reset: g.tcc_reset.as_ref().map(|t| (t.service.as_str(), t.bundle.as_str())), // night1213 grant-tcc
            };
            // ---- end night1201 system ----
            match heimdall_emergency::grants::write_grant(&self.reload_data, &user, &vault, id, &question, &label, &extra, agent::now_ms()) {
                Ok(_) => eprintln!("Question {id}: the user's click on {label:?} grants deleting {:?}, removing login items {:?}, making keychain {:?}, removing launch agent {:?} (for thread {thread:?}), pruning transcripts {:?} and resetting privacy entry {:?} for 30 minutes", g.delete, g.login_items, g.keychain, g.launch_agent.as_ref().map(|a| &a.label), g.prune_transcripts, g.tcc_reset.as_ref().map(|t| (&t.service, &t.bundle))),
                Err(e) => eprintln!("Question {id}: the grant on {label:?} was not written: {e}"),
            }
        }
    }
    /// `answer_card` commits the answer before it delivers it to the agent: a committed answer whose delivery failed
    /// is answered (its delivery waits in the outbox), not unanswered.
    fn answered_despite(&self, id: &str, e: &anyhow::Error) -> bool {
        let answered = self.mcp_actions.actions.as_ref().is_ok_and(|a| a.state(id).is_ok_and(|s| s == "answered"));
        if answered { eprintln!("Question {id} answered; its delivery waits: {e:#}"); }
        answered
    }
    /// Toby's pick for one question of an open card (`Pick` from the island): kept so a spoken choice can finish the
    /// card (`voice_choice`). Nothing is committed here.
    pub(super) fn record_pick(&self, id: &str, answer: &ui::agent_notice::QuestionAnswer) {
        if let Some(open) = self.pending_questions.lock().unwrap().get_mut(id) {
            open.picks.retain(|p| p.question_id != answer.question_id);
            if !answer.labels.is_empty() || answer.other.is_some() {
                open.picks.push(crate::mcp_actions::ask_answer(answer));
            }
        }
    }
    /// The cards still shown on the island, oldest first. A card the agent closed (`ask_close`), clicked, cancelled
    /// or expired leaves the list here, so it never takes his next words or triggers the lower d1 score (questions.rs).
    pub(super) fn open_cards(&self) -> Vec<super::questions::OpenCard> {
        let actions = self.mcp_actions.actions.as_ref().ok();
        let state = |id: &str| actions.map(|a| a.state(id).unwrap_or_default());
        let mut pending = self.pending_questions.lock().unwrap();
        // "pending": the island is drawing it right now (`Actions::ask` marks it shown after `show_question`). An expired
        // card takes no words (R8): the ledger refuses its answer, so it leaves the list here.
        let now = agent::now_ms();
        pending.retain(|id, q| q.expires_ms > now && state(id).is_none_or(|s| matches!(s.as_str(), "pending" | "shown")));
        let mut cards: Vec<_> = pending.iter()
            .filter(|(id, _)| state(id).is_none_or(|s| s == "shown"))
            .map(|(id, q)| super::questions::OpenCard { id: id.clone(), question: q.question.clone(), shown_ns: q.shown_ns, click_only: actions.is_some_and(|a| a.needs_click(id)) })
            .collect();
        cards.sort_by_key(|c| c.shown_ns);
        cards
    }
    /// Whether card `id` can no longer take an answer: the agent's card closed, answered, cancelled, expired or unknown
    /// to the ledger; a thread's card whose request is no longer its island's. A card that is still open is not gone,
    /// whatever a single answer's failure was.
    pub(crate) fn question_gone(&self, id: &str) -> bool {
        if let Some((island, _)) = crate::islands::binding::parse_card_id(id) {
            let Some(host) = crate::islands::host() else { return false };
            return !host.bindings.get(&island).and_then(|b| b.question).is_some_and(|q| crate::islands::binding::card_id(&island, &q.request) == id);
        }
        let Ok(actions) = self.mcp_actions.actions.as_ref() else { return false };
        let expired = self.pending_questions.lock().unwrap().get(id).is_some_and(|q| q.expires_ms <= agent::now_ms());
        match actions.state(id) {
            Ok(state) => expired || !matches!(state.as_str(), "pending" | "shown"),
            // No receipt: never asked, or gone from the ledger. Any other error (a held lock) is temporary.
            Err(e) => matches!(e.downcast_ref::<rusqlite::Error>(), Some(rusqlite::Error::QueryReturnedNoRows)),
        }
    }
    /// The cards on screen as Toby's utterance (`start_ns`..`end_ns`, host clock) sees them: whether one is up and
    /// whether the utterance falls in its answer window (questions.rs).
    pub(crate) fn card_state(&self, start_ns: u64, end_ns: u64) -> super::questions::CardState {
        super::questions::card_state(self.open_cards().into_iter().map(|c| c.shown_ns), start_ns, end_ns)
    }
    /// d1, his name or "send it" sent Toby's utterance `seq` to Heimdall: it may close a card or override a click.
    pub(crate) fn spoke_to_heimdall(&self, seq: u64) {
        let mut speech = self.card_speech.lock().unwrap();
        speech.insert(seq);
        while speech.len() > 256 { speech.pop_first(); }
    }
    /// The agent closed card `id` itself (`ask_close`): it no longer takes Toby's words.
    pub(crate) fn question_settled(&self, id: &str) {
        self.pending_questions.lock().unwrap().remove(id);
    }
    #[cfg(test)]
    /// A shown `ask` card at `shown_ns` (host clock) without the island; returns its id.
    pub(crate) fn test_open_card(&self, question: &str, shown_ns: u64) -> String {
        self.test_open_card_with(question, vec![agent::actions::AskItem::one(question, &["Yes", "No"])], shown_ns)
    }
    /// A shown `ask` card of `items` at `shown_ns` without the island; returns its id.
    #[cfg(test)]
    pub(crate) fn test_open_card_with(&self, question: &str, items: Vec<agent::actions::AskItem>, shown_ns: u64) -> String {
        let permit = self.agent_enabled.permit().unwrap();
        let actions = self.mcp_actions.actions.as_ref().unwrap();
        let body = json!({"questions": items}).to_string();
        let id = actions.receipt(&format!("test-card:{question}"), "ask", &body, Some(agent::now_ms() + agent::actions::QUESTION_LIFETIME_MS), &permit).unwrap();
        actions.set_state(&id, "shown", &permit).unwrap();
        let expires_ms = agent::now_ms() + agent::actions::QUESTION_LIFETIME_MS;
        self.pending_questions.lock().unwrap().insert(id.clone(), OpenQuestion { permit, question: question.into(), shown_ns, items, expires_ms, picks: Vec::new() });
        id
    }
    fn click_dropped(&self, id: &str, choice: &str) {
        eprintln!("Question {id}: click {choice:?} dropped; the user's voice answered it first");
        self.record_diagnostic("health", json!({"component":"agent-question","state":"click_superseded_by_voice","request_id":id,"choice":choice}));
    }
    /// A wake carrying Toby's speech (supervisor): the card he was answering closes now, showing his words, and the
    /// wake tells the agent so (questions.rs). Only his lines that were for Heimdall count (`spoke_to_heimdall`), and
    /// never a filler. Returns the lines for the wake instruction.
    pub(super) fn voice_closes(&self, through: Option<u64>) -> Vec<String> {
        use super::questions::Spoken;
        let counted = {
            let mut speech = self.card_speech.lock().unwrap();
            let counted: Vec<u64> = speech.iter().copied().filter(|s| through.is_none_or(|n| *s <= n)).collect();
            if let Some(n) = through { speech.retain(|s| *s > n); }
            counted
        };
        let spoken: Vec<Spoken> = {
            let context = self.send_context.lock().unwrap();
            context.snapshot().pending.into_iter()
                .filter(|t| through.is_none_or(|n| t.seq <= n) && t.speaker == "User" && counted.contains(&t.seq) && !super::questions::filler_only(&t.text))
                .map(|t| Spoken { end_ns: t.at_ns, text: t.text })
                .collect()
        };
        if spoken.is_empty() { return vec![]; }
        if self.mcp_actions.actions.is_err() { return vec![]; }
        let open = self.open_cards();
        let plan = super::questions::plan(&open, &spoken);
        // His words that are a choice on the card (ask_voice.rs) answer it. Other talk does not close the card: it stays
        // up, with the agent's thinking dots above it, until his click, a spoken choice, or its expiry.
        let choice = plan.close.as_ref().is_some_and(|(id, words)| self.voice_choice(id, &plan.close_lines, words).is_some());
        super::questions::notes(&plan, &open, choice)
    }
    /// Toby's words as the choice card `id` is waiting for (ask_voice.rs): the first question still open takes them.
    /// A card that is complete is committed and retracts with his words; a partial one keeps the pick, shows it, and
    /// stays open for the rest. `None` when the words are not a choice, so they close the card as before.
    fn voice_choice(&self, id: &str, lines: &[String], words: &str) -> Option<()> {
        if lines.is_empty() { return None; }
        let (permit, items, picks) = {
            let pending = self.pending_questions.lock().unwrap();
            let open = pending.get(id)?;
            (open.permit.clone(), open.items.clone(), open.picks.clone())
        };
        let current = items.iter().find(|i| !picks.iter().any(|p| p.question_id == i.id))?;
        let labels: Vec<String> = current.options.iter().map(|o| o.label.clone()).collect();
        // Each of the wake's utterances is parsed on its own, in the order Toby said them (R9). One that is not a choice
        // makes the wake talk: the card closes with his words, as before.
        let mut heard: Vec<Vec<usize>> = Vec::with_capacity(lines.len());
        for line in lines { heard.push(super::ask_voice::parse(line, &labels, current.multi_select)?); }
        // A multi-select keeps every pick, in option order, each once; a single select keeps the last choice only.
        let chosen: Vec<usize> = if current.multi_select {
            let mut all: Vec<usize> = heard.concat();
            all.sort_unstable();
            all.dedup();
            all
        } else {
            heard.pop()?
        };
        let answer = ui::agent_notice::QuestionAnswer {
            question_id: current.id.clone(),
            labels: chosen.iter().map(|&i| labels[i].clone()).collect(),
            other: None,
        };
        let mut picks = picks;
        picks.push(crate::mcp_actions::ask_answer(&answer));
        let ui = *self.notice_ui.lock().unwrap();
        if picks.len() < items.len() {
            if let Some(open) = self.pending_questions.lock().unwrap().get_mut(id) { open.picks = picks; }
            if let Some(ui) = ui { ui.send(ui::UiUpdate::AskSet { id: id.into(), answer }); }
            return Some(());
        }
        // Committed off this thread: the agent's delivery is served by the supervisor loop this wake runs on, so a drain
        // here would wait on itself (the click path runs in a blocking task for the same reason). The card stays up until
        // the commit is in: a refused commit leaves it answerable instead of retracting it (R8).
        let actions = self.mcp_actions.actions.clone().ok()?;
        if actions.state(id).ok()? != "shown" { return None; }
        let (id, words) = (id.to_owned(), words.to_owned());
        let spawned = std::thread::Builder::new().name("ask-voice-commit".into()).spawn(move || {
            if let Err(e) = commit_voice_choice(&actions, ui, &id, &picks, &permit, &words) {
                eprintln!("Question {id} not answered by voice; the card stays up: {e:#}");
            }
        });
        spawned.ok().map(|_| ())
    }
    pub fn voice(&self, source: &str, on: bool) {
        // The wake sound on the microphone is Heimdall audible too, not Toby's turn (speech_policy.rs).
        let heimdall = self.toby.audible() || self.voice_bank.line_playing() || self.speech_policy.cue_sounding(capture::host_now_ns());
        self.toby.set(source, on, heimdall);
        *self.voice_changed.lock().unwrap() = std::time::Instant::now();
        let mut voices = self.voices.lock().unwrap();
        if on {
            voices.insert(source.into());
        } else {
            voices.remove(source);
        }
    }
    pub fn is_speaking(&self) -> bool {
        !self.voices.lock().unwrap().is_empty()
    }
    /// Seconds since a microphone last stopped speaking; zero while one speaks.
    pub fn speech_quiet_seconds(&self) -> f64 {
        if self.is_speaking() { 0. } else { self.voice_changed.lock().unwrap().elapsed().as_secs_f64() }
    }
    /// Heimdall is talking or about to: with Speaking on, agent speech queued, synthesizing or playing, or a
    /// bank line. Agent speech that waits for Toby to finish (`hold`), or will wait for him at its first sample, is
    /// not: no barge-in judges a line he has not heard.
    pub fn heimdall_speaking(&self) -> bool {
        self.enabled.load(Ordering::Acquire) && ((self.agent_speech_busy() && !self.toby.defers()) || self.voice_bank.line_playing())
    }
    /// Remembers a text Heimdall is about to say, for two minutes (at most eight texts).
    pub fn note_spoken(&self, text: &str) {
        let mut spoken = self.spoken.lock().unwrap();
        spoken.push_back((std::time::Instant::now(), text.into()));
        while spoken.len() > 8 || spoken.front().is_some_and(|(at, _)| at.elapsed() > SPOKEN_MEMORY) {
            spoken.pop_front();
        }
    }
    /// What Heimdall said in the last two minutes, oldest first.
    #[cfg(test)]
    pub fn recent_speech(&self) -> String {
        let spoken = self.spoken.lock().unwrap();
        spoken.iter().filter(|(at, _)| at.elapsed() <= SPOKEN_MEMORY).map(|(_, t)| t.as_str()).collect::<Vec<_>>().join(" ")
    }
    /// Agent speech queued, synthesizing or playing.
    pub fn agent_speech_busy(&self) -> bool {
        self.queue.lock().unwrap().as_ref().is_some_and(|q| q.busy())
    }
    pub fn bank_identity(&self) -> (String, &'static str) {
        // Playing recorded PCM needs neither the generator nor its resident weights.
        (speak::drama3::VOICE.into(),speak::drama3::GENERATOR)
    }
    #[cfg(test)]
    pub(crate) fn test_speak(&self, text: &str) -> Result<u64> {
        self.queue.lock().unwrap().as_ref().context("no test queue")?.speak(text, "en")
    }
    /// Only before installing the callback. Never called while settings apply.
    pub fn initialize_delivery(&self, settings: &Settings) {
        use agent::delivery::StopReason;
        let intent = match std::fs::read(&self.intent_path) {
            Ok(bytes) => serde_json::from_slice::<StopIntent>(&bytes).context("read stop intent"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(StopIntent {
                generation: settings.delivery_generation, agent_off: settings.dry_run, heimdall_off: settings.paused,
            }),
            Err(e) => Err(e.into()),
        }.unwrap_or_else(|e| {
            eprintln!("Stop intent unreadable; Agent stays off: {e:#}");
            StopIntent { generation: settings.delivery_generation, agent_off: true, heimdall_off: settings.paused }
        });
        if let Err(e) = self.agent_enabled.seed_generation(intent.generation.max(settings.delivery_generation)) {
            eprintln!("Delivery epoch unreadable; Agent stays off: {e:#}");
            self.agent_enabled.intent(StopReason::Agent, false);
        }
        // Recovery is stop-only: an unversioned durable On is never authority
        // to reopen delivery over settings edited while the app was closed.
        if settings.dry_run || intent.agent_off { self.agent_enabled.intent(StopReason::Agent, false); }
        if settings.paused || intent.heimdall_off { self.listen_latch.intent(StopReason::Heimdall, false); }
    }
    /// The latch that orders `reason`: Listening (Heimdall) has its own, so it never touches the agent's
    /// delivery epoch; Agent and Quit share the delivery gate.
    fn latch(&self, reason: agent::delivery::StopReason) -> &agent::delivery::DeliveryGate {
        match reason { agent::delivery::StopReason::Heimdall => &self.listen_latch, _ => &self.agent_enabled }
    }
    /// Whether the latest explicit intent for `reason` is Off.
    pub fn stopped_for(&self, reason: agent::delivery::StopReason) -> bool {
        self.latch(reason).stopped_for(reason)
    }
    /// The generations of both latches: any explicit intent changes one of them.
    #[cfg(test)]
    pub fn intent_generation(&self) -> IntentGeneration {
        IntentGeneration { agent: self.agent_enabled.generation(), listen: self.listen_latch.generation() }
    }
    /// Both latches for a durable settings/intent snapshot: (generations, agent_off, listening_off).
    /// Each value is the latest of its own latch; a change racing the read persists again after it.
    pub fn stop_snapshot(&self) -> (IntentGeneration, bool, bool) {
        stop_snapshot(&self.agent_enabled, &self.listen_latch)
    }
    /// The UI callback's Agent/Heimdall intent. It stays pending until the pipeline
    /// processes its queued action, so no older settings-file value can override it.
    pub fn menu_intent(&self, reason: agent::delivery::StopReason, on: bool) {
        // Agent Off cancels what is queued: a phone turn waiting on it is over (remote.rs).
        if matches!(reason, agent::delivery::StopReason::Agent) && !on { crate::remote::phone_turn_failed(); }
        if matches!(reason, agent::delivery::StopReason::Quit) {
            self.agent_enabled.intent(reason, false);
            return;
        }
        let mut acceptance = self.intent_acceptance.lock().unwrap();
        if acceptance.closed && on { return; }
        if let Some(pending) = Self::pending(&self.menu_pending, reason) { pending.fetch_add(1, Ordering::AcqRel); }
        self.latch(reason).intent(reason, on);
        self.persist_intent(&mut acceptance);
    }
    pub(super) fn persist_intent(&self, acceptance: &mut IntentAcceptance) {
        // Late Off stays asynchronous on the UI thread. Exit must observe its
        // durable acknowledgement, even if it arrived after the final flush.
        let reply = acceptance.closed.then(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            acceptance.stops.push(rx);
            tx
        });
        let result = self.intent_writer.as_ref().map_err(|e| anyhow::anyhow!("{e}"))
            .and_then(|writer| writer.tx.as_ref().context("stop intent writer closed")?.send(IntentCommand::Persist(reply)).map_err(Into::into));
        if let Err(e) = result { eprintln!("Stop intent writer unavailable: {e:#}"); }
    }
    /// Automatic relaunch cannot exit until the independent writer durably has the latest stop intent.
    pub fn flush_intent(&self) -> Result<()> {
        self.intent_writer.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?.wait(None, IntentCommand::Flush)
    }
    /// Close On acceptance briefly, then release the lock for flush/helper I/O.
    /// Off remains accepted; wait only for its acknowledgements (250 ms total).
    /// `exit` must terminate immediately, with no I/O. Holding the short lock at
    /// that point orders termination after every accepted Off. Any return reopens.
    pub fn with_final_intent<T>(&self, prepare: impl FnOnce() -> Result<()>, exit: impl FnOnce() -> Result<T>) -> Result<T> {
        self.intent_acceptance.lock().unwrap().closed = true;
        let result = (|| {
            self.flush_intent()?;
            prepare()?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
            loop {
                let stops = {
                    let mut acceptance = self.intent_acceptance.lock().unwrap();
                    if acceptance.stops.is_empty() { return exit(); }
                    anyhow::ensure!(std::time::Instant::now() < deadline, "late stop intent did not finish; relaunch cancelled");
                    std::mem::take(&mut acceptance.stops)
                };
                for stop in stops {
                    stop.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                        .context("late stop intent did not finish; relaunch cancelled")?
                        .map_err(anyhow::Error::msg)?;
                }
            }
        })();
        let mut acceptance = self.intent_acceptance.lock().unwrap();
        acceptance.closed = false;
        // A future attempt's full flush covers these generations afresh.
        acceptance.stops.clear();
        result
    }
    /// Retire only the generation settings durably saved. All I/O remains owned by the independent writer.
    pub fn intent_saved_in_settings(&self, generation: IntentGeneration) -> Result<()> {
        self.intent_writer.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?
            .wait(Some(&self.intent_acceptance), |reply| IntentCommand::Saved(generation, reply))
    }
    pub fn menu_intent_processed(&self, reason: agent::delivery::StopReason) {
        if let Some(pending) = Self::pending(&self.menu_pending, reason) {
            let _ = pending.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
        }
    }
    /// A fresh settings.json Off/On, ordered at the latch like a menu intent. It
    /// yields (false) to a menu intent for the same reason that is still pending.
    pub fn file_intent(&self, reason: agent::delivery::StopReason, on: bool) -> bool {
        if matches!(reason, agent::delivery::StopReason::Quit) {
            self.agent_enabled.intent(reason, false);
            return true;
        }
        let mut acceptance = self.intent_acceptance.lock().unwrap();
        if acceptance.closed && on { return false; }
        let pending = Self::pending(&self.menu_pending, reason);
        let applied = self.latch(reason).intent_unless(reason, on, || pending.is_some_and(|p| p.load(Ordering::Acquire) > 0)).is_some();
        if applied { self.persist_intent(&mut acceptance); }
        applied
    }
    pub(super) fn pending(counts: &[AtomicU64; 2], reason: agent::delivery::StopReason) -> Option<&AtomicU64> {
        use agent::delivery::StopReason;
        match reason { StopReason::Agent => Some(&counts[0]), StopReason::Heimdall => Some(&counts[1]), StopReason::Quit => None }
    }
    #[cfg(test)]
    pub fn set_agent_enabled(&self, on: bool) {
        self.agent_enabled.store(on, Ordering::Release);
    }
    /// The barge-in decided Toby is talking to Heimdall over its speech: speech stops as for any interrupt, the next
    /// line waits for him (`hold`), and the lines cut before he heard all of them are told to the agent as context,
    /// in one note once their cancellations arrive (night pass V1: 19 Oct, four cut replies were never said and the
    /// agent believed they were).
    pub fn talked_over(&self) {
        self.toby.claim();
        self.speech_status();
        let jobs: Vec<u64> = self.speech_text.lock().unwrap().keys().copied().collect();
        self.cut_by_toby.lock().unwrap().extend(jobs);
        self.interrupt_as(super::speech_gate::Reach::Unheard);
    }
    /// Toby's Stop (the island's Stop button while Heimdall speaks; bug notes 2026-11-05T00-10-37 "we need some kind of
    /// stop button so I can stop you from speaking" and 2026-11-05T02-32-17 item 4): speech stops at once as for any
    /// interrupt (what plays, what is queued, held lines), and the press is a training signal, Toby 02:31: "this moment
    /// wasn't for Heimdall". It is journalled as `speech_stopped` with the words that woke the run and what was being
    /// said, for Decider V6's labels (docs/decision-chain.md), and the agent is told as context. The agent's turn goes
    /// on (the agent window's Stop ends it).
    ///
    /// The rest of the run whose reply was cut is shown on the island unsaid (its final reply came out loud right after
    /// the Stop, review 5 Nov), until Toby's own words reach the agent again (`SpeechPolicy::stop_run`). The answer is
    /// what was speaking at the press, for the label (`Pipeline::stop_press`).
    pub(crate) fn stop_pressed(&self) -> StopPress {
        let now=capture::host_now_ns();
        let mut spoken:Vec<(u64,String)>=self.speech_text.lock().unwrap().iter().map(|(j,t)|(*j,t.clone())).collect();
        spoken.sort_by_key(|(job,_)|*job);
        // The oldest job left is the one playing (or about to).
        let run=spoken.first().and_then(|(job,_)|self.speech_runs.lock().unwrap().get(job).cloned());
        let persona=spoken.first().is_some_and(|(job,_)|self.persona_jobs.lock().unwrap().contains_key(job));
        let spoken:Vec<String>=spoken.into_iter().map(|(_,t)|t).collect();
        let playing=self.heimdall_speaking();
        let speaking=playing || !spoken.is_empty();
        // night1130 speech-gate: what Stop drops is journalled with its reason.
        for job in self.speech_text.lock().unwrap().keys() {self.speech_gate.ending(*job,"stop_pressed");}
        self.interrupt();
        // ---- night1206 silentsend ---- Stop ends his open turn too: his next words go to the decider again.
        self.toby.close_turn("Stop");
        // Night 1127 (bug note 2026-11-27T13-10-42: the Stop button is the "shut up", and nothing replays later): a
        // skipped reply's retry still waiting is dropped too (its lines were shown on the island as they were skipped),
        // and the skip is released with the queue it covered.
        self.drop_skip_retry();
        #[cfg(not(feature = "public"))]
        if let Some(c)=crate::persona::conductor() {c.stop_speaking();}
        if !speaking {return StopPress::default();}
        // A persona's line (review 23 Nov): Stop ends that line only. It is no run's reply (nothing later is muted), the
        // moment is not a training signal about Heimdall, and the agent was not the one talking.
        if persona {
            self.persona_jobs.lock().unwrap().clear();
            eprintln!("Speech: user pressed Stop on a persona's line; that line stopped");
            return StopPress {playing,run:None,in_call:self.speech_policy.in_conversation(now),spoken,persona:true};
        }
        if let Some(run)=&run {self.speech_policy.stop_run(run.run);}
        eprintln!("Speech: user pressed Stop; Heimdall stopped talking (training signal: this moment wasn't for Heimdall)");
        self.record_diagnostic("speech_stopped",json!({"reason":"stop_button","label":"not_for_heimdall","in_call":self.speech_policy.in_conversation(now),
            "words":self.speech_policy.run_words(),"spoken":spoken}));
        let _=self.context_note("unheard-speech:stopped","The user pressed Stop while you were talking: this moment was not for you. Do not say it again unless they ask; keep any result on the island.".into());
        StopPress {playing,run,in_call:self.speech_policy.in_conversation(now),spoken,persona:false}
    }
    /// Stop (night 1127): the skipped reply's retry, if one is still waiting for Toby's pause, never wakes the agent; the
    /// skipped lines stay on the island as they were shown.
    fn drop_skip_retry(&self) {
        let pending=self.skip_retry.lock().unwrap().pending.take();
        let mut lines=pending.unwrap_or_default();
        lines.extend(std::mem::take(&mut *self.skipped.lock().unwrap()));
        *self.skipped_notice.lock().unwrap()=None;
        self.skipped_addressed.store(false,Ordering::Release);
        self.toby.resume();
        if lines.is_empty() {return;}
        // No note: the Stop's own note tells the agent the moment was not for it, and "answer fresh" would replay it.
        eprintln!("Hold: Stop dropped a skipped reply's retry ({} line(s)); nothing of it is said later",lines.len());
    }
    /// The call state now sets how loud Heimdall sounds (bug note 2026-11-05T00-10-37): in a call his voice is quieter
    /// (`speech_policy::voice_gain`); out of one, full level at once. It holds and queues nothing (night 1127, bug note
    /// 2026-11-27T13-11-43: only Toby's own voice holds a line, `hold`). The one place both are set, read as speech is queued (`speak`), as a bank line or acknowledgement starts
    /// (`voice_bank::play_line`) and as each sentence starts playing (the spoken-text hook). Review 5 Nov: they were set
    /// only when the agent queued speech, so the in-call name ack played at full level and lines after the call stayed
    /// quiet until the agent spoke again. Returns the level.
    pub(crate) fn apply_call_level(&self) -> f32 {
        let now = capture::host_now_ns();
        let gain = self.speech_policy.voice_gain(now);
        // App-wide (unit tests never set it: the speak crate's level is one for the whole test process).
        #[cfg(not(test))]
        speak::set_voice_gain(gain);
        #[cfg(test)]
        self.test_levels.lock().unwrap().push(gain);
        gain
    }
    /// Line `job` is persona mode's (`mcp_actions::Host::say_as`, op `persona:` or `persona-note:`); `speaker`, the
    /// persona's label for his own line.
    pub(crate) fn persona_speech(&self,job:u64,speaker:Option<String>) {
        let live:HashSet<u64>=self.speech_text.lock().unwrap().keys().copied().collect();
        let mut jobs=self.persona_jobs.lock().unwrap();
        jobs.retain(|j,_|live.contains(j));
        jobs.insert(job,speaker);
    }
    /// The sentence starting now is the live persona's own line (fresh review 23 Nov: Heimdall's lines in persona mode
    /// wore his header): the oldest queued line is the one playing (as `stop_pressed` reads it), and it is his when it
    /// was queued with his speaker label; an acknowledgement playing is Heimdall's.
    pub(crate) fn persona_line_playing(&self) -> bool {
        if self.voice_bank.ack_playing() { return false }
        let playing=self.speech_text.lock().unwrap().keys().min().copied();
        playing.is_some_and(|job|self.persona_jobs.lock().unwrap().get(&job).is_some_and(Option::is_some))
    }
    /// Persona mode ended (fresh review 23 Nov): the persona's own lines still queued or playing are dropped; Heimdall's
    /// lines (his own, the mode's notes) go on. Returns how many were dropped.
    pub(crate) fn drop_persona_speech(&self) -> usize {
        let live:HashSet<u64>=self.speech_text.lock().unwrap().keys().copied().collect();
        let his:Vec<u64>=self.persona_jobs.lock().unwrap().iter().filter(|(j,s)|s.is_some()&&live.contains(j)).map(|(j,_)|*j).collect();
        if his.is_empty() { return 0 }
        // The one playing is his: the island's speaking look ends with it.
        if live.iter().min().is_some_and(|j|his.contains(j)) { super::speech::cut_speech(); }
        if let Some(q) = self.queue.lock().unwrap().as_ref() { q.cancel_jobs(&his); }
        his.len()
    }
    /// Line `job` is Loki's (`mcp_actions::Host::say_as`, op `loki:`).
    pub(crate) fn loki_speech(&self,job:u64) {
        self.speech_text.lock().unwrap().remove(&job);
        self.loki_jobs.lock().unwrap().insert(job);
    }
    /// Back to Heimdall: Loki's lines still queued or playing stop. How many.
    pub(crate) fn drop_loki_speech(&self) -> usize {
        let his:Vec<u64>=self.loki_jobs.lock().unwrap().iter().copied().collect();
        if his.is_empty() { return 0 }
        super::speech::cut_speech();
        if let Some(q) = self.queue.lock().unwrap().as_ref() { q.cancel_jobs(&his); }
        his.len()
    }
    /// Reply `job` was queued for the current run (`mcp_actions::Host::say_as`).
    pub(crate) fn run_speech(&self,job:u64) {
        let tag=self.speech_policy.run_tag();
        let live:HashSet<u64>=self.speech_text.lock().unwrap().keys().copied().collect();
        let mut runs=self.speech_runs.lock().unwrap();
        runs.retain(|j,_|live.contains(j));
        runs.insert(job,tag);
    }
    // Never use global Stop here. A later answer may already be queued.
    pub(super) fn guest_cut(&self, source: &str, at: u64, who: &str, output: &speak::OutputJob) -> bool {
        let queue = self.queue.lock().unwrap();
        let Some(q) = queue.as_ref() else { return false };
        if !q.permit.is_current() { return false; }
        let live = self.speech_text.lock().unwrap();
        let protected = self.addressed_jobs.lock().unwrap();
        if protected.contains(&output.id) || !live.contains_key(&output.id) { return false; }
        let jobs: Vec<_> = live.keys().copied().filter(|id| *id >= output.id && !protected.contains(id)).collect();
        let mut cuts = self.cut_by_toby.lock().unwrap();
        self.speech_policy.with_guest_voice(source, at, who, || {
            if !q.cancel_output_jobs(output, &jobs, |played| {
                #[cfg(test)]
                if self.test_audible.load(Ordering::Acquire) { return true; }
                played && self.toby.audible()
            }) { return false; }
            self.cut_by_guest.store(true, Ordering::Release);
            cuts.extend(jobs);
            true
        })
    }
    /// The line playing now (the oldest job left, as `stop_pressed` reads it) is an answer in a run Toby started by name
    /// or his key, or one the agent said with `now` (`addressed_jobs`). Bug note 2026-11-13T15-32-42 (Toby: "the reply
    /// is spoken even on a call"): such an answer is not stopped by guest voices, only by his own talk-over
    /// (`talked_over`) or Stop. Other speech keeps the 5 Nov rule.
    pub(crate) fn answer_playing(&self)->bool {
        let oldest=self.speech_text.lock().unwrap().keys().copied().min();
        oldest.is_some_and(|job|self.addressed_jobs.lock().unwrap().contains(&job))
    }
    /// A guest's voice that would have cut Heimdall left his answer playing: noted, not spoken.
    fn answer_kept(&self,source:&str,who:Option<&str>) {
        eprintln!("A guest on the call spoke while Heimdall answered the user: kept playing ({source})");
        self.record_diagnostic("speech_kept",json!({"reason":"his_answer","source":source,"speaker":who}));
    }
    /// Listening mode (bridge/call_interrupt.rs, Toby 13 Nov: only he and the listened guest may interrupt): one look
    /// at the voice that began at `at_ns` on call source `source`, `GUEST_CUT_AFTER` or more after it began. Returns
    /// whether to look again after `call_interrupt::POLL`. It cuts only when the tracker puts a listened guest's track
    /// in the voice; anything else (another guest, an unnamed voice, noise, no verdict yet) is noted once
    /// (`speech_kept`) and leaves Heimdall talking (night 1130, Toby 29 Nov 08:17). Listening turned off meanwhile: no
    /// call voice cuts.
    pub(crate) fn listened_guest_tick(&self,source:&str,at_ns:u64,now_ns:u64,kept_noted:&mut bool)->bool {
        use super::call_interrupt::CallVoiceWho;
        if self.speech_policy.voice_open_since(source)!=Some(at_ns) {return false;}
        if !self.speech_policy.listening_guests() {return false;}
        // Nothing left to say.
        if !self.heimdall_speaking() && !self.heimdall_audible() && self.speech_text.lock().unwrap().is_empty() {return false;}
        let open_ns=now_ns.saturating_sub(at_ns);
        if open_ns>super::speech_policy::OPEN_VOICE_MAX.as_nanos() as u64 {return false;}
        let output = self.queue.lock().unwrap().as_ref().and_then(|q| q.output_job());
        let who=match self.speech_policy.voice_who(source,at_ns) {
            CallVoiceWho::MayInterrupt(who) => who,
            // No verdict yet: unidentified is not listened to (night 1130); look again while the voice lasts.
            CallVoiceWho::Pending => return true,
            CallVoiceWho::Bystander(who) => {
                if !*kept_noted {
                    *kept_noted=true;
                    self.record_diagnostic("speech_kept",json!({"reason":"not_listened","source":source,"speaker":who,"after_ms":open_ns/1_000_000}));
                }
                return true;
            }
        };
        // Between two sentences: look again when the next one is audible.
        if !self.speech_policy.in_conversation(now_ns) || !self.heimdall_audible() {return true;}
        let Some(output) = output else { return true };
        if self.addressed_jobs.lock().unwrap().contains(&output.id) {
            if !*kept_noted {*kept_noted=true;self.answer_kept(source,Some(&who));}
            return true;
        }
        if !self.guest_cut(source, at_ns, &who, &output) { return true; }
        eprintln!("A listened-to guest on the call spoke while Heimdall talked: stopped (guest_voice, {source}, {who})");
        self.record_diagnostic("speech_stopped",json!({"reason":"guest_voice","source":source,"listening":true,"speaker":who,"after_ms":open_ns/1_000_000}));
        false
    }
    /// Heimdall's voice is reaching the speaker now (agent speech or a bank line), not merely queued.
    pub(super) fn heimdall_audible(&self)->bool {
        #[cfg(test)]
        if self.test_audible.load(Ordering::Acquire) {return true;}
        self.toby.audible() || self.voice_bank.line_playing()
    }
    pub fn interrupt(&self) {
        self.interrupt_as(super::speech_gate::Reach::Quiet);
    }
    /// The phone's Stop (`/v1/speech/stop`: his tap, or his mute while Heimdall speaks): `interrupt`, with what it cuts
    /// journalled as stopped on the phone, his choice (bug note 2026-12-15T02-53-07: a result's reply it cuts is quiet).
    pub(crate) fn stop_from_the_phone(&self) {
        self.stopped_by_him("stopped_on_the_phone");
    }
    /// His own Stop (`reason`: `stop_pressed` for the window, the island or a spoken stop phrase; `stopped_on_the_phone`):
    /// `interrupt`, with each line it cuts journalled for that reason, so a task result's reply it cuts is his quiet,
    /// never a miss (bug note 2026-12-15T02-53-07). Lines cut for any other reason keep theirs.
    pub(crate) fn stopped_by_him(&self,reason:&'static str) {
        for job in self.speech_text.lock().unwrap().keys() {self.speech_gate.ending(*job,reason);}
        if reason != "stopped_on_the_phone" { crate::remote::cancel_phone_speech(); }
        self.interrupt();
    }
    /// `interrupt`, and how it ends a held line that answers a task result: `Quiet` for his Stop, Cancel or Speaking
    /// off; `Unheard` when he talked over Heimdall (`talked_over`; bug note 2026-12-15T02-53-07).
    fn interrupt_as(&self, how: super::speech_gate::Reach) {
        // Lines held for after a call are not said once Toby stopped or talked over Heimdall (review 4 Nov).
        self.speech_policy.drop_held_as("dropped: speech was stopped", capture::host_now_ns(), how);
        self.stop_speech();
        self.settle_answer_lines();
    }
    /// Stops what plays and what is queued, keeping lines held in a call: a typed message is Toby talking to Heimdall,
    /// so the newest held line is said for it (bug 2026-11-04T17-48-24, bridge/speech_policy.rs).
    pub(crate) fn stop_speech(&self) {
        self.speech_status(); // Retain completed playback before retiring cancelled jobs.
        super::speech::cut_speech();
        // The reason is taken now, not when the cancellation event is drained later.
        if !self.enabled.load(Ordering::Acquire) {
            let jobs:Vec<u64>=self.speech_text.lock().unwrap().keys().copied().collect();
            self.unheard_by_mode.lock().unwrap().extend(jobs);
        }
        self.voice_bank.interrupt();
        if let Some(q) = self.queue.lock().unwrap().as_ref() {
            q.interrupt();
        }
        // The Speed sample is speech too: Stop ends it, including one still waiting for Jarvis (E3.1, E8.5).
        if let Some(q) = self.sample_queue.lock().unwrap().as_ref() {
            q.interrupt();
        }
    }
    /// The current voice speed as a rate (1.0 natural).
    pub fn voice_rate(&self) -> f32 {
        self.voice_speed.load(Ordering::Acquire) as f32 / 100.
    }
    /// Speaking ▸ Speed was released: one short sentence at the new speed, always in Jarvis. A Jarvis who is not
    /// resident (Heimdall paused, Speaking off) is loaded for it and kept briefly afterwards; the slider row shows the
    /// load. Not agent speech: no decider turn, no reply window, no bank recording; a newer sample replaces one still
    /// playing.
    pub fn play_voice_sample(&self) -> Result<u64> {
        let mut queue = self.sample_queue.lock().unwrap();
        if let Some(q) = queue.as_ref() { q.interrupt(); }
        self.sample_generation.fetch_add(1, Ordering::AcqRel);
        // One sample at a time: a voice's sample stops for the Speed slider's.
        self.voice_previews.stop();
        // Resident from now until the sample has played (the residency tick honours the hold), loading at once. Only
        // when Jarvis is the chosen voice: another voice says its own sample (night 1022 menu).
        if !self.speech_voices.engine_active() && self.speech_voices.route() == crate::speech_voice::Route::Jarvis {
            *self.sample_hold.lock().unwrap() = Some(std::time::Instant::now() + SAMPLE_LOAD_WAIT + SAMPLE_KEEP);
            self.drama3.configure(true);
        }
        if queue.is_none() {
            *queue = Some(speak::SpeechQueue::new(
                LazySynth {
                    drama3: Some(self.drama3.clone()),
                    session: self.archive_session.lock().unwrap().clone().context("speech archive session missing")?,
                    record: None,
                    speed: self.voice_speed.clone(),
                    voices: Some(self.speech_voices.clone()),
                    sample: Some(SampleVoice { hold: self.sample_hold.clone(), generation: self.sample_generation.clone(), note: {
                        let ui = *self.notice_ui.lock().unwrap();
                        Arc::new(move |note| if let Some(u) = ui { u.send(ui::UiUpdate::VoiceSample(note)); })
                    } }),
                },
                self.voice_bank.exclusive(speak::CoreAudioOutput),
            ));
        }
        let sample = self.speech_voices.sample_text().unwrap_or_else(|| VOICE_SAMPLE.to_owned());
        queue.as_ref().unwrap().speak(sample, "en")
    }
    /// Whether the Speed slider's sample needs Jarvis resident now.
    pub fn sample_holds_jarvis(&self) -> bool {
        self.sample_hold.lock().unwrap().is_some_and(|until| std::time::Instant::now() < until)
    }
    // ---- night1130 speech-gate ----
    /// A queued line ended: played, stopped once heard, skipped unheard (Toby talking, Stop, a cut, his words), shown as
    /// text (Speaking off), or failed. Journalled once in the speech gate's shape (bridge/speech_gate.rs), read before the
    /// event's own bookkeeping clears the job's marks.
    fn journal_speech_event(&self,event:&speak::SpeechEvent) {
        let (job,outcome,reason):(u64,&str,Option<String>)=match event {
            speak::SpeechEvent::Complete{job,..}=>(*job,"played",None),
            speak::SpeechEvent::Failed{job,error} if *error==super::hold::hold_skipped()=>(*job,"skipped",Some("toby_talking".into())),
            speak::SpeechEvent::Failed{job,error}=>(*job,"failed",Some(error.to_string())),
            speak::SpeechEvent::Cancelled{job,heard}=>{
                let cut=self.cut_by_toby.lock().unwrap().contains(job);
                let outcome=if *heard {"stopped"} else {"skipped"};
                if self.unheard_by_mode.lock().unwrap().contains(job) {(*job,"shown",Some("speaking_off".into()))}
                else if cut && self.cut_by_guest.load(Ordering::Acquire) {(*job,outcome,Some("guest_talked_over".into()))}
                else if cut {(*job,outcome,Some("toby_talked_over".into()))}
                else {(*job,outcome,None)}
            }
            _=>return,
        };
        let text=self.speech_text.lock().unwrap().get(&job).cloned();
        // Bug note 2026-12-15T02-53-07: a task result's reply settles that result by how it ended.
        if let Some((answers,why))=self.speech_gate.ended(job,outcome,reason.as_deref(),text.as_deref()) {
            use super::speech_gate::Reach;
            // Skipped while he talked, it waits only when it is held for his silence (a notice run's line, not a
            // persona's: `speech_event`); otherwise it is shown as text and never replayed: a miss.
            let held=self.speech_policy.is_notice_job(job) && !self.persona_jobs.lock().unwrap().contains_key(&job);
            let how=match super::speech_gate::reach(outcome,why.as_deref()) { Reach::Waits if !held=>Reach::Unheard, how=>how };
            self.answer_end(&answers,how,text.as_deref().unwrap_or_default(),true);
        }
    }
    // ---- end night1130 speech-gate ----
    pub(super) fn speech_event(&self,event:speak::SpeechEvent) {
        let route = self.emergency.setup_route();
        self.setup_playback.lock().unwrap().event(&event, route.as_deref(), self.agent_route_epoch.load(Ordering::Acquire));
        self.journal_speech_event(&event); // night1130 speech-gate: every queued line's end, once
        // Loki's line (`loki_speech`): its end is his alone; nothing of it reaches Heimdall's conversation or notes.
        if let speak::SpeechEvent::Failed{job,..}|speak::SpeechEvent::Cancelled{job,..}|speak::SpeechEvent::Complete{job,..}=&event {
            if self.loki_jobs.lock().unwrap().remove(job) {
                self.addressed_jobs.lock().unwrap().remove(job);
                self.speech_policy.forget_job(*job);
                self.unheard_by_mode.lock().unwrap().remove(job);
                self.cut_by_toby.lock().unwrap().remove(job);
                self.speech_text.lock().unwrap().remove(job);
                self.settle_notes(false);
                return;
            }
        }
        match event {
            speak::SpeechEvent::Failed {job,error}=>{
                self.addressed_jobs.lock().unwrap().remove(&job);
                self.unheard_by_mode.lock().unwrap().remove(&job);
                self.cut_by_toby.lock().unwrap().remove(&job);
                let unheard=self.speech_text.lock().unwrap().remove(&job);
                // ---- quiet hold (lane S, night 1113): a notice's line skipped while Toby talked waits for his silence ----
                let notice=self.speech_policy.forget_job(job);
                // A persona's line (bug note 2026-11-27T18-56-00): his, not the agent's reply. Toby was talking, so
                // it shows as his text; it never joins the agent's "not said" note or wakes the agent.
                let persona=self.persona_jobs.lock().unwrap().remove(&job);
                if let Some(speaker)=persona.filter(|_|error==super::hold::hold_skipped()) {
                    if let Some(text)=unheard {self.persona_line_unsaid(speaker.as_deref(),&text);}
                } else
                if error==super::hold::hold_skipped() && notice.is_some() {
                    if let (Some(text),Some(notice))=(unheard,notice) {self.hold_for_quiet(&text,notice);}
                } else
                // ---- end quiet hold ----
                if error==super::hold::hold_skipped() {
                    // Toby was talking when it would have played (night pass 1022): not said; the reply stays in the
                    // pull-down, its lines show as one island line and the agent is told once for the reply, when it
                    // is over (`settle_notes`, bug note 2026-10-26T18-35-49). Speech itself is fine.
                    // His answer (an addressed run): the retry may speak in a call. Shown on the island at once, as
                    // quiet text (bug note 2026-11-05T02-32-37: "held replies sometimes show nothing for minutes").
                    if self.speech_policy.addressed_now() {self.skipped_addressed.store(true,Ordering::Release);}
                    if let Some(text)=unheard {self.skipped.lock().unwrap().push(text);self.show_skipped_live();}
                } else {
                    eprintln!("Speech failed: {error}");
                    self.speech_failed();
                    if let Some(text)=unheard {self.unheard_line(&text);}
                }
            },
            speak::SpeechEvent::Cancelled {job,heard}=>{
                self.addressed_jobs.lock().unwrap().remove(&job);
                self.speech_policy.forget_job(job); // quiet hold (lane S)
                let unheard=self.speech_text.lock().unwrap().remove(&job);
                // Speaking switched off mid-line: the agent was told it was queued, so Toby reads it instead.
                // Toby talking over it (barge-in) stops it on purpose and shows nothing; if he heard its start, the
                // line still joins the decider's conversation, as the final reply always did before it was spoken
                // through this queue (review 19 Oct). A line cut before any audio was never said.
                let cut=self.cut_by_toby.lock().unwrap().remove(&job);
                if self.unheard_by_mode.lock().unwrap().remove(&job) { if let Some(text)=unheard {self.unheard_line(&text);} }
                else if let Some(text)=unheard {
                    if heard {self.spoken_line(&text,capture::host_now_ns());} // A prefix never attests the full line.
                    if cut {self.missed.lock().unwrap().push((text,heard));}
                }
            }
            speak::SpeechEvent::PlaybackEnded {completed_at,..}=>{
                let at=capture::host_now_ns().saturating_sub(completed_at.elapsed().as_nanos() as u64);
                self.playback_ended(at);
            }
            speak::SpeechEvent::Complete {job,completed_at,..}=>{
                // A line reached Toby: a later skipped reply may wake the agent once again.
                self.skip_retry.lock().unwrap().spent=false;
                self.addressed_jobs.lock().unwrap().remove(&job);
                self.speech_policy.forget_job(job); // quiet hold (lane S)
                self.unheard_by_mode.lock().unwrap().remove(&job);
                self.cut_by_toby.lock().unwrap().remove(&job);
                let said=self.speech_text.lock().unwrap().remove(&job);
                // A persona's line is his in the record, and not something Heimdall told Toby (review 23 Nov).
                let persona=self.persona_jobs.lock().unwrap().remove(&job).flatten();
                if let Some(text)=said {
                    let at=capture::host_now_ns().saturating_sub(completed_at.elapsed().as_nanos() as u64);
                    {
                        let mut context=self.send_context.lock().unwrap();
                        context.append_at(persona.as_deref().unwrap_or("Heimdall"),&text,false,at);
                        if let Err(e)=self.persist_send_context(&context) {eprintln!("Send context evidence failed: {e:#}");}
                    }
                    if persona.is_none() {
                        self.told(&text);
                        crate::chat_read::mark_heard(job);
                    }
                }
                self.clear_speech_failures();
            }
        }
        self.settle_notes(false);
    }
    /// Sends the batched speech notes once their jobs have settled: the talked-over lines when every cut job has; the
    /// skipped lines once the skipped reply is over (the agent's turn has ended and no line is left), which also
    /// releases the skip (`hold::TobyVoice::resume`). `idle`: the speech queue had nothing left, read before its last
    /// events were drained; jobs it never reported (a retired queue) then hold nothing back.
    fn settle_notes(&self,idle:bool) {
        let cut_settled={let mut cut=self.cut_by_toby.lock().unwrap();if idle {cut.clear();}cut.is_empty()};
        // Nothing queued: no answer of his is waiting (a retired queue never reports its jobs). Read again: a line
        // queued since `idle` was read keeps its mark.
        if idle && !self.agent_speech_busy() {self.addressed_jobs.lock().unwrap().clear();}
        if cut_settled {
            let missed=std::mem::take(&mut *self.missed.lock().unwrap());
            if !missed.is_empty() {self.missed_lines(&missed);}
        }
        let working=self.send_context.lock().unwrap().working;
        if self.toby.skipping() && !working && (idle || self.speech_text.lock().unwrap().is_empty()) {
            self.toby.resume();
            let skipped=std::mem::take(&mut *self.skipped.lock().unwrap());
            self.after_skip(skipped);
        }
    }
    /// A skipped reply is over and no wake of Toby's carried its note (night 1022 review 1: if his next words never
    /// wake the agent, the call gate or a "wait" verdict, he would never get an answer). The agent is woken once,
    /// after his pause ends, with the note, and answers fresh; what it says then follows the same speech rules. One
    /// retry per skipped reply: if that answer is skipped too, the agent is told as context only, until a line
    /// reaches Toby or his words reach the agent.
    ///
    /// Bug notes 2026-11-04T20-52-24 and 2026-11-05T00-14-40 (23:44:09 name wake, 23:44:54 skipped, 23:45:16 retry,
    /// 23:47:23 held, 23:57:23 dropped stale): the retry of a skipped answer to Toby's address by name carries that
    /// address (`SpeechPolicy::addressed_flag`), set as the retry wakes the agent, so its fresh answer may be spoken in
    /// the call; the first run settling had cleared it.
    fn after_skip(&self,lines:Vec<String>) {
        let addressed=self.skipped_addressed.swap(false,Ordering::AcqRel);
        if lines.is_empty() {return;}
        self.show_skipped(&lines);
        let mut retry=self.skip_retry.lock().unwrap();
        if let Some(pending)=retry.pending.as_mut() {pending.extend(lines);retry.addressed|=addressed;return;}
        if retry.spent {drop(retry);let _=self.context_note("unheard-speech:skipped",skipped_note(&lines));return;}
        retry.spent=true;
        retry.pending=Some(lines);
        retry.addressed=addressed;
        drop(retry);
        let (toby,retry,gate,address,mic_decisions)=(self.toby.clone(),self.skip_retry.clone(),self.agent_enabled.clone(),self.speech_policy.addressed_flag(),self.speech_policy.mic_decisions_watcher());
        let tx=self.agent_commands.lock().unwrap().clone();
        std::thread::spawn(move || {
            let begun=std::time::Instant::now();
            let mut quiet:Option<std::time::Instant>=None;
            // `after_skip` raced the user's in-flight wake (decider sent at
            // 18:21:51.997, supervisor ran `drop_held_speech` at 18:21:52.099) and sent a separate `skipped-reply:`
            // notice 59 ms early. Check `awaiting_final()` before `mic_decisions.strong_count() > 1` to linearize with
            // `mic_decision()` -> `final_arrived()`, and re-check under `retry`'s lock to linearize with
            // `drop_held_speech()` -> `drop(pending_reservation)`.
            let reserved=|| toby.holds() || toby.awaiting_final() || mic_decisions.strong_count()>1;
            let (lines,addressed)=loop {
                std::thread::sleep(std::time::Duration::from_millis(40));
                if retry.lock().unwrap().pending.is_none() {return;}
                let elapsed=begun.elapsed();
                let timed_out=elapsed>=RETRY_LIMIT;
                if !timed_out {
                    if reserved() {quiet=None;continue;}
                    if quiet.get_or_insert_with(std::time::Instant::now).elapsed()<RETRY_GRACE {continue;}
                } else if mic_decisions.strong_count()>1 && elapsed<RETRY_LIMIT+super::hold::FINAL_WAIT {
                    continue;
                }
                let mut r=retry.lock().unwrap();
                if r.pending.is_none() {return;}
                let elapsed=begun.elapsed();
                let timed_out=elapsed>=RETRY_LIMIT;
                if (!timed_out && reserved())
                    || (mic_decisions.strong_count()>1 && elapsed<RETRY_LIMIT+super::hold::FINAL_WAIT)
                {
                    if !timed_out {quiet=None;}
                    continue;
                }
                let addressed=std::mem::take(&mut r.addressed);
                break (r.pending.take(),addressed);
            };
            let Some(lines)=lines else {return};
            let (Ok(permit),Some(tx))=(gate.permit(),tx) else {return};
            let (ack,_)=std::sync::mpsc::channel();
            if addressed {address.store(true,Ordering::Release);}
            eprintln!("Hold: a skipped reply's note woke the agent after the user's pause; it answers fresh{}",if addressed {", and may speak in the call (his address carried)"} else {""});
            if tx.send(Command::Notice{id:format!("{SKIPPED_RETRY}:{}",uuid::Uuid::new_v4()),text:skipped_note(&lines),permit,ack}).is_err() {eprintln!("Skipped reply not told to the agent: supervisor stopped");}
        });
    }
    // ---- quiet hold (lane S, night 1113) ----
    /// A notice run's line Toby talked over before it started: shown on the island at once as quiet text, and held to
    /// be said once he has been quiet a moment (`speech_policy::SpeechPolicy::hold_quiet`, `replay_held`).
    pub(crate) fn hold_for_quiet(&self,text:&str,notice:super::speech_policy::NoticeJob) {
        let replay=notice.first_held.is_some();
        self.speech_policy.hold_quiet(text,notice,capture::host_now_ns());
        eprintln!("Hold: a notice's line would have played while the user talked; held for a pause (up to {} s)",super::speech_policy::HELD_FOR.as_secs());
        // A replayed line skipped again was shown when it was first held.
        if !replay {self.unheard_line(text);}
    }
    // ---- end quiet hold ----
    /// A skipped reply's lines, never said, as one island line (bug note 2026-10-26T18-35-49: "I didn't hear anything
    /// and you didn't say it"): the path a line takes with Speaking off, so it also joins the decider's conversation.
    /// Its lines were shown as they were skipped (`show_skipped_live`): that island line gets the reply's whole text
    /// and nothing new is shown.
    fn show_skipped(&self,lines:&[String]) {
        if lines.is_empty() {return;}
        eprintln!("Hold: a reply skipped while the user talked is shown on the island ({} line(s))",lines.len());
        let text=lines.join(" ");
        let Some((id,shown))=self.skipped_notice.lock().unwrap().take() else {return self.unheard_line(&text)};
        if shown!=text {self.show_notice(&text,Some(&id));}
        self.island_line_said(&text,capture::host_now_ns());
    }
    /// Bug note 2026-11-05T02-32-37 (Toby, 02:32): "a reply that isn't spoken must still appear on the island right
    /// away as a quiet text island"; skipped lines showed only once the reply was over, minutes later in a long turn.
    /// Each skipped line shows at once: one island line for the reply, its text growing as more of it is skipped. It
    /// joins the decider's conversation once, when the reply is over (`show_skipped`).
    fn show_skipped_live(&self) {
        let text=self.skipped.lock().unwrap().join(" ");
        if text.trim().is_empty() {return;}
        let id=self.skipped_notice.lock().unwrap().as_ref().map(|(id,_)|id.clone());
        let new=id.is_none();
        if let Some(id)=self.show_notice(&text,id.as_deref()) {*self.skipped_notice.lock().unwrap()=Some((id,text));}
        // A skipped reply shown as text makes the held-reply cue once, so it never vanishes silently (night 1115).
        if new {self.speech_policy.held_cue(capture::host_now_ns());}
    }
    /// An island line of `text`, or `update` of one already shown; its id.
    fn show_notice(&self,text:&str,update:Option<&str>)->Option<String> {
        // Drama 3's delivery tags (21 Nov) are for the voice alone; a skipped reply reads without them.
        let text=&speak::drama3::without_delivery_tags(text);
        let shown=self.agent_enabled.permit().and_then(|p| {
            let actions=self.mcp_actions.actions.as_ref().map_err(|e|anyhow::anyhow!(e.clone()))?;
            actions.notice(&format!("unheard-speech:{}",uuid::Uuid::new_v4()),text,"info",update,&p)
        });
        shown.map_err(|e|eprintln!("Skipped reply not shown: {e:#}")).ok()
    }
    /// The final reply's speech jobs among `jobs` were dropped unsaid: it stays in the island's pull-down as text Toby
    /// has to read, so the next reply keeps it above itself (`unread`, bug note 22 Oct 15:13).
    fn final_dropped(&self,jobs:&[u64]) {
        let mut shown=self.final_shown.lock().unwrap();
        if !shown.as_ref().is_some_and(|(final_jobs,_)|jobs.iter().any(|j|final_jobs.contains(j))) {return;}
        let (_,text)=shown.take().unwrap();
        drop(shown);
        // The chat panel still marks it never heard (faint), as for any held line dropped unsaid.
        crate::chat_history::withdrawn(&text);
        self.unread.lock().unwrap().shown_as_text(&text,std::time::Instant::now());
    }
    /// The island's pull-down: the last reply, or its withdrawal.
    fn reply_to_island(&self,update:ui::UiUpdate,individual:&str) -> Option<String> {
        #[cfg(test)]
        self.test_island.lock().unwrap().push(update.clone());
        // ---- phone endpoint (remote.rs): the pull-down's reply as shown ----
        let id = if let ui::UiUpdate::LastReply(text)=&update {
            FINAL_ORIGIN.with(|o| crate::remote::publish_individual(text,individual,&o.borrow()))
        } else { None };
        if let Some(ui)=*self.notice_ui.lock().unwrap() {
            ui.send(match (update, &id) {
                (ui::UiUpdate::LastReply(text),Some(key)) => ui::UiUpdate::PublishedReply(text,key.clone()),
                (other,_) => other,
            });
        }
        id
    }
    /// A new run started while a skip latch from an earlier one was still up (its lines not yet settled): the
    /// earlier reply's lines still queued are dropped unheard with the skipped ones, and the latch is released so
    /// the new run's speech plays (night 1022 review 3: a T3 completion arriving right after a skip was silenced).
    fn new_run(&self) {
        if !self.toby.skipping() {return;}
        let mut dropped:Vec<(u64,String)>=vec![];
        if let Some(q)=self.queue.lock().unwrap().as_ref() {
            while let Ok(event)=q.events.try_recv() {self.speech_event(event);}
            if self.toby.skipping() && !self.speech_text.lock().unwrap().is_empty() {
                q.interrupt();
                dropped=self.speech_text.lock().unwrap().drain().collect();
                for (job,_) in &dropped {self.speech_gate.ending(*job,"a_new_run_after_a_skip");} // night1130 speech-gate
            }
        }
        if !self.toby.skipping() {return;}
        self.toby.resume();
        // The skipped reply stays in the pull-down and its lines are shown (`after_skip`).
        dropped.sort_by_key(|(job,_)|*job);
        // ---- quiet hold (lane S, night 1113): a notice run's queued lines wait for his silence too ----
        dropped.retain(|(job,text)| match self.speech_policy.forget_job(*job) {
            Some(notice)=>{self.hold_for_quiet(text,notice);false}
            None=>true,
        });
        // ---- end quiet hold ----
        let mut skipped=std::mem::take(&mut *self.skipped.lock().unwrap());
        skipped.extend(dropped.into_iter().map(|(_,text)|text));
        eprintln!("Hold: a new run started; the earlier skipped reply is released ({} line(s))",skipped.len());
        self.after_skip(skipped);
    }
    /// A wake carrying Toby's words is being delivered (bridge/supervisor.rs): agent speech still waiting for him
    /// (`hold`) is stale, since what he said usually changes what is worth saying (night review 20 Oct). It is dropped
    /// unheard with every line queued behind it, and the wake carries the line telling the agent what he did not hear
    /// (prompt: "Toby talked over you…"). Speech he is hearing is the barge-in's; with nothing waiting, nothing happens.
    ///
    /// Night pass 1022: lines skipped because he was talking (`hold`) are told in the same wake, and the skip is
    /// released, so the agent's answer to his words plays.
    /// The acknowledgement line for the wake carrying Toby's words through exactly `through` (taken once). A line
    /// left by an earlier wake that never went out is dropped, never told to a later one.
    pub(crate) fn take_ack_line(&self, through: Option<u64>) -> Option<String> {
        let mut said = self.ack_said.lock().unwrap();
        match (&*said, through) {
            (Some((seq, _)), Some(t)) if *seq == t => said.take().map(|(_, line)| line),
            (Some((seq, _)), Some(t)) if *seq < t => { said.take(); None }
            _ => None,
        }
    }

    pub(crate) fn drop_held_speech(&self) -> Option<String> {
        let queue=self.queue.lock().unwrap();
        // A quiet notice survives retirement of the queue that skipped it.
        // Its wake still owns the note even if no replacement exists yet.
        let q=queue.as_ref();
        if q.is_none() && !self.speech_policy.has_held() { return None; }
        if let Some(q)=q {
            while let Ok(event)=q.events.try_recv() {self.speech_event(event);}
        }
        let skipping=self.toby.skipping();
        let mut dropped:Vec<(u64,String)>=vec![];
        if let Some(q)=q.filter(|_| self.toby.drop_held() || skipping) {
            q.interrupt();
            // Still under the queue's lock: a line `speak` queues after the interrupt is not taken for a dropped one.
            dropped=self.speech_text.lock().unwrap().drain().collect();
            for (job,_) in &dropped {self.speech_gate.ending(*job,"his_words_reached_the_agent");} // night1130 speech-gate
            eprintln!("Hold: user's words reached the agent; {} waiting line(s) dropped unheard",dropped.len());
        }
        // Released only after the interrupt: a line of the skipped reply still queued never plays.
        self.toby.resume();
        drop(queue);
        dropped.sort_by_key(|(job,_)|*job);
        let jobs:Vec<u64>=dropped.iter().map(|(job,_)|*job).collect();
        self.final_dropped(&jobs);
        // His words reached the agent: they carry a skipped reply still waiting for its retry, and the next skipped
        // reply may retry again.
        let mut skipped={let mut retry=self.skip_retry.lock().unwrap();retry.spent=false;retry.addressed=false;retry.pending.take().unwrap_or_default()};
        self.skipped_addressed.store(false,Ordering::Release);
        // Lines skipped while he talked show now; the retry's were shown when it took them.
        let unshown=std::mem::take(&mut *self.skipped.lock().unwrap());
        self.show_skipped(&unshown);
        skipped.extend(unshown);
        // The lines dropped here are stale, but never vanish: unsaid, they show as text (night pass 16-17 Nov: at
        // 11:15:25, 14:40:47, 15:21:04, 17:14:49, 17:26:11 and 17:39:28 on 16 Nov a held reply was neither said nor
        // shown, and the agent was told so).
        let dropped:Vec<String>=dropped.into_iter().map(|(_,text)|text).collect();
        if !dropped.is_empty() {
            eprintln!("Hold: {} line(s) his words made stale are shown on the island as text",dropped.len());
            self.unheard_line(&dropped.join(" "));
        }
        // ---- quiet hold (lane S, night 1113): notices held for his silence join his wake (shown when held) ----
        // Lines held after an arrival home were never said or shown: they get their own note (review n16).
        let (quiet,arrival)=self.speech_policy.take_quiet();
        if !quiet.is_empty() {eprintln!("Hold: user's words carry {} notice line(s) held for silence",quiet.len());}
        if !arrival.is_empty() {eprintln!("Hold: user's words carry {} line(s) held after arrival home",arrival.len());}
        skipped.splice(0..0,quiet);
        // ---- end quiet hold ----
        if !skipped.is_empty() {eprintln!("Hold: user's words carry the note for {} skipped line(s) to the agent",skipped.len());}
        let notes:Vec<String>=[(!arrival.is_empty()).then(||super::speech_policy::arrival_note(&arrival)),(!skipped.is_empty()).then(||skipped_note(&skipped)),(!dropped.is_empty()).then(||dropped_note(&dropped))].into_iter().flatten().collect();
        (!notes.is_empty()).then(||notes.join("\n"))
    }
    /// Called once for each reply (`heimdall_final_answer`: each finished model turn, or a run's settlement), with
    /// Pi's stop reason. The reply path
    /// (`agent::reply`): the final text is what Toby hears or reads, so what is left of it after this
    /// turn's `speak` lines goes through the same path a `speak` call takes (Heimdall's voice with Speaking on, an
    /// island line with it off), and joins the decider's conversation that way. A silent reply (`NO_REPLY`), an
    /// aborted or failed one says nothing. The whole reply as written goes to the island's pull-down
    /// (`UiUpdate::LastReply`). Playback receipts alone still own the follow-up clock.
    pub(crate) fn agent_final_answer(&self, text: &str, stop_reason: &str) -> Result<()> {
        self.agent_final_answer_from(text, stop_reason, &[])
    }
    /// ---- dup1214 ---- `agent_final_answer` for a reply that is the relay's messages `origin` (their mirror notice ids
    /// without the part, `emergency::reply_origin`): its spoken copy names them (`hook::with_spoken_origin`), so the
    /// chat shows the message once (bug note 2026-12-14T17-34-11). Empty: a line of its own, as before.
    /// Only the reply's own `say` carries it: held speech a skipped answer drains is not this message.
    pub(crate) fn agent_final_answer_from(&self, text: &str, stop_reason: &str, origin: &[String]) -> Result<()> {
        FINAL_ORIGIN.with(|o| *o.borrow_mut() = origin.to_vec());
        let r = self.final_answer_inner(text, stop_reason);
        FINAL_ORIGIN.with(|o| o.borrow_mut().clear());
        // Bug note 2026-12-15T02-53-07 (15 Dec 02:51:59 result, 02:52:02 NO_REPLY): the final answer to one task result
        // was passed on, whatever became of it (silent, skipped, held, failed, queued, shown).
        if let Some(input)=REPLY_INPUT.with(|i| i.borrow().clone()) { self.answer_final(&input); }
        r
    }
    /// ---- dup1214 ---- the provenance the final reply's own `say` runs under: its messages (`FINAL_ORIGIN`), the rest
    /// of what is in scope kept.
    fn final_provenance(&self) -> super::speech_policy::Provenance {
        super::speech_policy::Provenance {
            origin: FINAL_ORIGIN.with(|o| o.borrow().clone()),
            // Bug note 2026-12-15T02-53-07: only this answer names the result it answers; nothing in scope lends it one.
            answers: REPLY_INPUT.with(|i| i.borrow().clone()),
            ..super::speech_policy::Provenance::current()
        }
    }
    fn final_answer_inner(&self, text: &str, stop_reason: &str) -> Result<()> {
        // A skipped answer may drain other held speech. Only the actual final say inherits this route.
        let setup_route = SETUP_REPLY.take();
        // Loki's private mode (loki/mod.rs): Heimdall's reply while Loki is on air is held for his return, never said
        // into Loki's span.
        // ---- dup1214 ---- held under the message it is (`FINAL_ORIGIN`), said under it at Loki's return.
        #[cfg(not(feature = "public"))]
        if self.final_provenance().scope(|| crate::loki::heimdall_holds(text)) { let _ = self.replies.lock().unwrap().finish(text, stop_reason); return Ok(()); }
        // Bug note 2026-11-14T09-16-42: what this turn's `speak` lines said, before `finish` takes them.
        let spoken=self.replies.lock().unwrap().spoken().join("\n");
        let mut reply=self.replies.lock().unwrap().finish(text,stop_reason);
        // Drama 3's delivery tags (21 Nov) are for the voice alone: the pull-down and the unread record read the reply
        // without them; `say` keeps them for Jarvis.
        reply.shown=reply.shown.map(|shown|speak::drama3::without_delivery_tags(&shown));
        // Night 1122: a reply skipped because Toby was talking is not what he heard; only this turn's `speak` lines are
        // (T3's 19:00 restart notice said he heard two lines at 17:31 and 18:49 that he never heard).
        let skipping=self.toby.skipping();
        // Spoken lines are recorded as they play (`speech_event`): one held in a call and dropped stale was recorded
        // here as heard (21 Nov 18:49). Here only what reaches him as text to read.
        if self.replies_are_read() {
            self.told(&told_text(&speak::drama3::without_delivery_tags(&spoken),reply.shown.as_deref().filter(|_|!skipping)));
        }
        {
            let mut context=self.send_context.lock().unwrap();
            context.working=false;
            self.persist_send_context(&context)?;
        }
        // Bug note 22 Oct 15:13: a reply never wipes one shown as text that Toby has probably not read yet. The pull-down
        // shows those first and this one last, and the agent learns, as context, which one he probably missed.
        let arrival=reply.shown.as_deref().map(|shown|self.unread.lock().unwrap().arrive(shown,std::time::Instant::now()));
        let mut read_id=None;
        if let Some(arrival)=&arrival {
            if let Some(note)=super::unread::note(&arrival.missed) {let _=self.context_note(super::unread::UNREAD_NOTE,note);}
            read_id=self.reply_to_island(ui::UiUpdate::LastReply(arrival.pull_down.clone()),reply.shown.as_deref().unwrap_or_default());
        }
        *self.final_shown.lock().unwrap()=None;
        // Night pass 1022: a reply already skipped because Toby was talking is skipped to its end; it stays in the
        // pull-down as text he has to read, its lines show once it is over and the note follows (`settle_notes`, bug
        // note 2026-10-26T18-35-49).
        if skipping {
            if let Some(shown)=&reply.shown {self.unread.lock().unwrap().shown_as_text(shown,std::time::Instant::now());}
            if let Some(say)=reply.say {
                self.record_diagnostic("speech_skipped",json!({"event":"the rest of a reply skipped: the user was talking"}));
                if self.speech_policy.addressed_now() {self.skipped_addressed.store(true,Ordering::Release);}
                self.skipped.lock().unwrap().push(say);
                self.show_skipped_live();
            }
            self.speech_status();
            return Ok(());
        }
        let Some(say)=reply.say else {return Ok(())};
        // Agent Off or Heimdall Off since the turn settled: nothing more is said.
        let Ok(permit)=self.agent_enabled.permit() else {return Ok(())};
        let op=format!("final-reply:{}",uuid::Uuid::new_v4());
        let before:HashSet<u64>=self.speech_text.lock().unwrap().keys().copied().collect();
        // ---- dup1214 ---- a line held on its way (the arrival settle, his silence) keeps it (`speech_policy::Provenance`).
        let provenance=self.final_provenance();
        FINAL_ORIGIN.with(|o| o.borrow_mut().clear());
        let previous=READ_REPLY.replace(read_id);
        let said=provenance.scope(|| Self::with_setup_reply(setup_route, || self.mcp_actions.say(self,&say,agent::reply::language(&say),&op,&permit)));
        READ_REPLY.replace(previous);
        if let Err(e)=&said {eprintln!("Final reply not said: {e:#}");}
        // Shown as text, not said: Toby has to read it before the next reply may take its place.
        if let (Ok(said),Some(shown))=(&said,&reply.shown) {
            if said==crate::mcp_actions::Host::SHOWN_ON_ISLAND {self.unread.lock().unwrap().shown_as_text(shown,std::time::Instant::now());}
        }
        // Its speech jobs: dropped unheard for a wake of his later, it stays as text he has to read (`final_dropped`).
        if let Some(shown)=&reply.shown {
            let jobs:HashSet<u64>=self.speech_text.lock().unwrap().keys().filter(|j|!before.contains(j)).copied().collect();
            if !jobs.is_empty() {*self.final_shown.lock().unwrap()=Some((jobs,shown.clone()));}
        }
        Ok(())
    }
    /// Whether replies reach Toby as text to read rather than his Mac's voice: Speaking off, the phone owns the
    /// output, or another Heimdall is the voice (`mcp_actions::Host::say_as`, before its holds).
    fn replies_are_read(&self)->bool {
        !self.enabled.load(Ordering::Acquire) || crate::remote::phone_owns_output() || (crate::edition::COEXIST && t3::quiet::on())
    }
    // Correlate a local or phone outcome with told_offers.delivery. Only
    // supervisor-generated opaque keys are safe here, never task or reply text.
    pub(crate) fn result_receipt_key(input: &str) -> Option<&str> {
        let key = input.strip_suffix(":held").unwrap_or(input);
        let digest = key.strip_prefix("notice-")?;
        (digest.len() == 64 && digest.bytes().all(|c| c.is_ascii_hexdigit())).then_some(key)
    }
    /// Bug note 2026-12-15T02-53-07: one receipt for the task result of relay input `input` (`t3::told`).
    fn receipt(&self,input:&str,kind:&'static str,text:&str) {
        #[cfg(test)]
        self.test_receipts.lock().unwrap().push((input.to_owned(),kind));
        if let Some(key) = Self::result_receipt_key(input) {
            eprintln!("speech: task delivery {key} outcome={kind}");
        }
        let Some(workers)=self.mcp_actions.workers.lock().unwrap().clone() else {return};
        let r=match kind {
            "played"=>workers.told_answer(input,text,agent::now_ms(),t3::told::Reached::Played).map(|_|()),
            "quiet"=>workers.told_answer(input,text,agent::now_ms(),t3::told::Reached::ByChoice).map(|_|()),
            "unheard"=>workers.told_unheard(input).map(|_|()),
            _=>workers.told_in_flight(input).map(|_|()),
        };
        if let Err(e)=r {eprintln!("t3: told record not kept: {e:#}");}
    }
    /// What the lines answering `input` came to so far, changed by `f` (a result not followed yet starts empty).
    fn answer<R>(&self,input:&str,f:impl FnOnce(&mut AnswerLines)->R)->R {
        let mut lines=self.answer_lines.lock().unwrap();
        let i=match lines.iter().position(|(id,_)|id==input) {
            Some(i)=>i,
            None=>{
                lines.push_back((input.to_owned(),AnswerLines::default()));
                while lines.len()>ANSWERS_KEPT {lines.pop_front();}
                lines.len()-1
            }
        };
        f(&mut lines[i].1)
    }
    /// Bug note 2026-12-15T02-53-07: a line answering the task result of relay input `input` is on its way to Toby
    /// (queued for the Mac, sent to the phone named with its turn, held for the arrival settle). Its end decides
    /// (`answer_end`); meanwhile the result is never offered again.
    pub(crate) fn answer_out(&self,input:&str) {
        self.answer(input,|a|{a.out+=1;a.linked+=1;});
        self.receipt(input,"in_flight","");
    }
    /// Bug note 2026-12-15T02-53-07 (review of the first fix): a line answering the task result of relay input `input`
    /// ended `how`; `counted`: it was on its way (`answer_out`), not ended before it left. Played whole: told, once. His
    /// own quiet (Speaking off, his Stop, another Heimdall, Agent off, the voice's memory refusal): settled, never
    /// counted as heard. Unheard (cut, failed, dropped, lost): a miss, given to `t3::told` once the turn's final answer
    /// was passed on and no other line of it is still on its way, so a `speak` line cut before the turn's own answer
    /// never brings the result back while that answer may still tell it. `Waits`: held for his silence, still on its way.
    pub(crate) fn answer_end(&self,input:&str,how:super::speech_gate::Reach,text:&str,counted:bool) {
        use super::speech_gate::Reach;
        let kind=self.answer(input,|a| {
            if counted && how!=Reach::Waits {a.out=a.out.saturating_sub(1);}
            match how {
                Reach::Played|Reach::Quiet if a.settled=>None,
                Reach::Played=>{a.settled=true;Some("played")}
                Reach::Quiet=>{a.settled=true;Some("quiet")}
                Reach::Unheard if a.final_done && a.out==0 && !a.settled && !a.missed && !a.unsure=>{a.missed=true;Some("unheard")}
                Reach::Unheard|Reach::Waits=>None,
            }
        });
        if let Some(kind)=kind {self.receipt(input,kind,text);}
    }
    /// Bug note 2026-12-15T02-53-07: the relay's final answer to the task result of relay input `input` was passed on.
    /// Settled by a line already: nothing more. A line of the turn still on its way (its `speak` line, the answer's own
    /// speech): that line's end decides. None (NO_REPLY with no `speak` line, every line missed, or the answer never
    /// left: skipped while he talked, failed, Agent off, held by Loki): an explicit miss, offered once more.
    fn answer_final(&self,input:&str) {
        // What the phone and the held lines settled meanwhile counts first.
        self.settle_answer_lines();
        let spoke=TURN_SPEAKS.with(|n| n.get());
        let kind=self.answer(input,|a| {
            a.final_done=true;
            a.unsure|=spoke>a.linked;
            if a.settled || a.missed {None}
            // A line of it still on its way, or one its turn spoke that was not linked to it: not known to be missed.
            else if a.out>0 || a.unsure {Some("in_flight")}
            else {a.missed=true;Some("unheard")}
        });
        if let Some(kind)=kind {self.receipt(input,kind,"");}
    }
    /// Bug note 2026-12-15T02-53-07 (review of the second fix): the task result of relay input `input` was assigned to a
    /// relay turn (steered, busy, or a folded message) that ended saying nothing after it (`emergency::silent_after`):
    /// an explicit miss, once. Settled already, missed already, or a line of it still on its way: nothing.
    pub(crate) fn answer_missed(&self,input:&str) {
        self.settle_answer_lines();
        let miss=self.answer(input,|a| {
            a.final_done=true;
            let miss=!a.settled && !a.missed && a.out==0;
            if miss {a.missed=true;}
            miss
        });
        if miss {self.receipt(input,"unheard","");}
    }
    /// Bug note 2026-12-15T02-53-07: the ends of result replies the phone reported (`remote::phone_told`) and of held
    /// lines that will never be said (`SpeechPolicy::take_answer_ends`), applied. From `Host::replay_held` (every
    /// capture event) and before a final answer is weighed.
    pub(crate) fn settle_answer_lines(&self) {
        for (input,how,text) in crate::remote::phone_told::take_settled().into_iter().chain(self.speech_policy.take_answer_ends()) {
            self.answer_end(&input,how,&text,true);
        }
    }
    /// A main-voice line that never reached the queue (`speech_gate::Gate::line`), and what it says of the task result
    /// it answers (`Provenance::answers`, in scope while `say_as` decides). `counted`: a held line said now, already on
    /// its way since it was held.
    pub(crate) fn gate_line(&self,line:super::speech_gate::Line,outcome:&str,reason:Option<&str>,text:&str,op:&str,counted:bool) {
        self.speech_gate.line(line,outcome,reason,text,op);
        if let Some(answers)=super::speech_policy::Provenance::current().answers {
            self.answer_end(&answers,super::speech_gate::reach(outcome,reason),text,counted);
        }
    }
    /// Bug note 2026-11-14T09-16-42: what reached Toby (a line as it plays, or a reply he reads) is what he heard of
    /// the task results it speaks of (`t3::told`); a silent, aborted, failed or never-played line tells nothing.
    fn told(&self,said:&str) {
        if said.trim().is_empty() {return;}
        #[cfg(test)]
        self.test_told.lock().unwrap().push(said.to_owned());
        let Some(workers)=self.mcp_actions.workers.lock().unwrap().clone() else {return};
        if let Err(e)=workers.told_reply(said,agent::now_ms()) {eprintln!("t3: told record not kept: {e:#}");}
    }
    /// A plan usage-limit event from the agent's extension (`agent/runtime/quota.mjs`): a spent limit with its reset, or
    /// the five-hour window past 80%. Every event is logged under `quota:`; a new one is said once through the reply
    /// path (Heimdall's voice, or the island line with Speaking off). The extension marks failures within a window it
    /// already reported as repeats, and the receipt is keyed by the window, so a Pi restart never says it twice.
    pub(crate) fn quota_notice(&self,v:&Value) {
        eprintln!("{}",quota_log(v));
        // The background jobs on that provider wait for its reset or the next success (audit 27 Oct, F8).
        if let Some(p)=v["provider"].as_str() {
            if v["event"]=="warning" { crate::background_gate::quota_warned(p,v["resets_at_ms"].as_u64(),agent::now_ms()); }
            if v["event"]=="limit" { crate::background_gate::quota_spent(p,v["resets_at_ms"].as_u64(),agent::now_ms()); }
        }
        let line=v["line"].as_str().unwrap_or_default();
        if v["repeat"]==true || line.is_empty() {return;}
        let Ok(permit)=self.agent_enabled.permit() else {eprintln!("quota: not said: the agent is off");return};
        let op=format!("quota:{}",v["key"].as_str().unwrap_or(line));
        if let Err(e)=self.mcp_actions.say(self,line,"en",&op,&permit) {eprintln!("quota: not said: {e:#}");}
    }
    /// A line Heimdall said without sound (a `speak` shown as text, or a question card): it joins the decider's
    /// conversation as a Heimdall turn. Only real playback opens the 30-second reply window
    /// (docs/briefs/decider-phase2-text.md), so this never does.
    pub(crate) fn island_line_said(&self,text:&str,at:u64) {
        self.island_line_said_as("Heimdall",text,at);
    }
    /// `island_line_said` for another speaker: a persona's line shown as text is his.
    pub(crate) fn island_line_said_as(&self,speaker:&str,text:&str,at:u64) {
        let mut context=self.send_context.lock().unwrap();
        context.append_at(speaker,text,false,at);
        if let Err(e)=self.persist_send_context(&context) {eprintln!("Island line context evidence failed: {e:#}");}
    }
    /// An `ask` question: one Heimdall turn now. When it is also spoken, its playback still opens the reply window
    /// but does not add the turn a second time.
    pub(crate) fn question_asked(&self,text:&str,job:Option<u64>,at:u64) {
        if let Some(job)=job {self.speech_text.lock().unwrap().remove(&job);}
        self.island_line_said(text,at);
    }
    /// The lines Toby talked over before he heard all of them (`talked_over`), in one note: context for the agent, no
    /// turn, so it knows what he missed when he finishes. Not replayed by itself: what he said over it usually changes
    /// what is worth saying, so the agent decides with his words in hand (prompt: "Talked over"). The reply as written
    /// stays in the island's pull-down.
    /// Cut by a guest on the call talking (`listened_guest_tick`), the note says so.
    pub(super) fn missed_lines(&self,lines:&[(String,bool)]) {
        let started:Vec<&str>=lines.iter().filter(|(_,heard)|*heard).map(|(text,_)|text.as_str()).collect();
        let unheard:Vec<&str>=lines.iter().filter(|(_,heard)|!*heard).map(|(text,_)|text.as_str()).collect();
        let who=if self.cut_by_guest.swap(false,Ordering::AcqRel) {"Someone on the call started talking, so you stopped"} else {"The user talked over you"};
        let note=match (started.is_empty(),unheard.is_empty()) {
            (false,true)=>format!("{who}; he heard only the start of: {}",started.join(" ")),
            (true,false)=>format!("{who} before he heard: {}",unheard.join(" ")),
            (false,false)=>format!("{who}; he heard only the start of: {} He did not hear: {}",started.join(" "),unheard.join(" ")),
            (true,true)=>return,
        };
        let _=self.context_note("unheard-speech:cut",note);
    }
    /// A context note for the agent (no turn). Sent without waiting: the supervisor may be the caller. An error when it
    /// was not handed to the supervisor (Agent off, no supervisor, the supervisor stopped): the note is not delivered.
    pub(crate) fn context_note(&self,kind:&str,text:String)->Result<()> {
        let permit=self.agent_enabled.permit().map_err(|e|anyhow::anyhow!("Agent is off ({e:#})"))?;
        let tx=self.agent_commands.lock().unwrap().clone().ok_or_else(||anyhow::anyhow!("the agent's supervisor is not running"))?;
        let (ack,_)=std::sync::mpsc::channel();
        if tx.send(Command::Notice{id:format!("{kind}:{}",uuid::Uuid::new_v4()),text,permit,ack}).is_err() {
            eprintln!("Speech note not told to the agent: supervisor stopped");
            anyhow::bail!("the agent's supervisor stopped");
        }
        Ok(())
    }
    /// Queued speech that was never heard (synthesis failed, or Speaking went off mid-line): shown once as the
    /// island line, and entered as a Heimdall turn.
    pub(crate) fn unheard_line(&self,text:&str) {
        let text=&speak::drama3::without_delivery_tags(text);
        let shown=self.agent_enabled.permit().and_then(|p| {
            let actions=self.mcp_actions.actions.as_ref().map_err(|e|anyhow::anyhow!(e.clone()))?;
            actions.notice(&format!("unheard-speech:{}",uuid::Uuid::new_v4()),text,"info",None,&p)
        });
        if let Err(e)=shown {eprintln!("Unheard speech not shown: {e:#}");return;}
        self.island_line_said(text,capture::host_now_ns());
    }
    /// A persona's line skipped because Toby was talking (night 1127, bug note 2026-11-27T18-56-00): shown on the
    /// island as text and recorded as his line, never told to the agent (it is not the agent's reply, and the persona
    /// answers Toby's new words himself).
    fn persona_line_unsaid(&self,speaker:Option<&str>,text:&str) {
        eprintln!("Hold: a persona's line was not said: the user was talking; shown as text on the island");
        let text=&speak::drama3::without_delivery_tags(text);
        let shown=self.agent_enabled.permit().and_then(|p| {
            let actions=self.mcp_actions.actions.as_ref().map_err(|e|anyhow::anyhow!(e.clone()))?;
            actions.notice(&format!("unheard-speech:persona:{}",uuid::Uuid::new_v4()),text,"info",None,&p)
        });
        if let Err(e)=shown {eprintln!("Persona line not shown: {e:#}");}
        if let Some(speaker)=speaker {self.island_line_said_as(speaker,text,capture::host_now_ns());}
    }
    /// Toby's words reached the persona (pipeline/utterances.rs, persona mode): he is talking with the persona, so a
    /// skip latched by the persona's earlier answer is released and the answer to these words plays by the same rules
    /// (bug note 2026-11-27T18-56-00). The latch otherwise waited for the agent's turn to end, and the agent is not in
    /// this conversation. Lines of the agent's own skipped reply keep their note.
    pub(crate) fn persona_heard(&self) {
        if !self.toby.skipping() {return;}
        // Drain what settled first: a persona line still queued from the earlier answer is dropped below.
        let queue=self.queue.lock().unwrap();
        if let Some(q)=queue.as_ref() {
            while let Ok(event)=q.events.try_recv() {self.speech_event(event);}
            let his:Vec<u64>={let live=self.speech_text.lock().unwrap();self.persona_jobs.lock().unwrap().keys().copied().filter(|j|live.contains_key(j)).collect()};
            if !his.is_empty() {q.cancel_jobs(&his);}
        }
        drop(queue);
        // Night 1127 review: a skip that also covers Heimdall's own reply (its skipped lines wait in `skipped` for the
        // agent's note) is the agent's latch, released when that reply settles; his words to the persona must not
        // let the rest of Heimdall's reply play without its first half.
        if !self.skipped.lock().unwrap().is_empty() {
            eprintln!("Hold: user's words reached the persona; the skip stays, it covers Heimdall's own reply");
            return;
        }
        self.toby.resume();
        eprintln!("Hold: user's words reached the persona; the skip of the earlier answer is released");
    }
    pub(crate) fn spoken_line(&self,text:&str,at:u64) {
        let mut context=self.send_context.lock().unwrap();
        context.append_at("Heimdall",text,false,at);
        if let Err(e)=self.persist_send_context(&context) {eprintln!("Spoken line context evidence failed: {e:#}");}
    }
    /// The agent is in a run (its last report).
    pub fn agent_in_run(&self) -> bool {
        self.run_active.load(Ordering::Acquire)
    }
    pub(super) fn agent_working(&self, working: bool) -> Result<()> {
        {
            let mut context=self.send_context.lock().unwrap();
            if context.working!=working {context.working=working;self.persist_send_context(&context)?;}
        }
        if working && !self.run_active.swap(true,Ordering::AcqRel) {self.new_run();}
        if !working {self.run_active.store(false,Ordering::Release);}
        Ok(())
    }
    pub(crate) fn playback_ended(&self, at: u64) {
        let mut context=self.send_context.lock().unwrap();
        context.finished_ns=Some(context.finished_ns.unwrap_or(0).max(at));
        if let Err(e)=self.persist_send_context(&context) {eprintln!("Playback context evidence failed: {e:#}");}
    }
    pub fn speech_status(&self) -> Option<String> {
        // Read before the drain: a queue with nothing left has sent every event by then.
        let idle=!self.agent_speech_busy();
        if let Some(q)=self.queue.lock().unwrap().as_ref() {while let Ok(event)=q.events.try_recv(){self.speech_event(event);}}
        self.settle_notes(idle);
        let stale=self.speech_failures.lock().unwrap().1.is_some_and(|at| at.elapsed()>=SPEECH_FAILURE_SHOWN_FOR);
        if stale {self.clear_speech_failures();}
        self.mcp_actions.replay_held(self); // Lines held in a call, said once it is over (speech_policy.rs).
        self.speech_status.lock().unwrap().clone()
    }
    /// One spoken line failed (synthesis or playback, or the queue could not take it). "Speech unavailable" (the
    /// menu's "Heimdall can't speak right now") shows only from `SPEECH_FAILURES_SHOWN` failures in a row, and clears
    /// with the next line that plays, Speaking off, or `SPEECH_FAILURE_SHOWN_FOR` after the last failure (review
    /// 23 Oct, finding 12: one failed line kept it up until the next spoken reply, maybe hours later).
    fn speech_failed(&self) {
        let mut failures=self.speech_failures.lock().unwrap();
        *failures=(failures.0+1,Some(std::time::Instant::now()));
        if failures.0>=SPEECH_FAILURES_SHOWN {*self.speech_status.lock().unwrap()=Some("Speech unavailable".into());}
    }
    /// A line played, or Speaking was switched off: no speech problem stands.
    pub(crate) fn clear_speech_failures(&self) {
        *self.speech_failures.lock().unwrap()=(0,None);
        self.speech_status.lock().unwrap().take();
    }
    #[cfg(test)]
    pub(crate) fn test_guarded_speech_queue(&self, synth: impl speak::Synthesizer, output: impl speak::AudioOutput) {
        *self.queue.lock().unwrap() = Some(Speech::new(synth, output, self.agent_enabled.permit().unwrap()));
    }
    /// A test speech queue behind the real hold (bridge/hold.rs), as the app builds it.
    #[cfg(test)]
    pub(crate) fn test_held_speech_queue(&self, synth: impl speak::Synthesizer, output: impl speak::AudioOutput) {
        self.test_guarded_speech_queue(super::hold::HeldSynth { inner: synth, toby: self.toby.clone() }, super::hold::HeldOutput { inner: output, toby: self.toby.clone() });
    }
    #[cfg(test)]
    pub(crate) fn test_finish_speech(&self) -> Result<()> {
        // The wait never holds the queue lock: the cut that sends the terminal event (`stop_speech`) takes that lock
        // too. Waiting under it for 2 s starved a cutting thread the test had raced past (it saw `cut_by_guest`, set
        // just before `stop_speech`) until the wait timed out (flaky
        // listening_the_listened_guest_joining_another_voice_stops_heimdall, full check 4 Dec under GPU load). The
        // receiver is borrowed out for the wait, so other drains still cannot take the event this test waits for.
        let events=std::mem::replace(&mut self.queue.lock().unwrap().as_mut().unwrap().queue.events,std::sync::mpsc::channel().1);
        let finished=(|| loop {
            let event=events.recv_timeout(std::time::Duration::from_secs(2))?;
            let terminal=!matches!(event,speak::SpeechEvent::PlaybackEnded {..});
            self.speech_event(event);
            if terminal {return Ok(());}
        })();
        if let Some(q)=self.queue.lock().unwrap().as_mut() {q.queue.events=events;}
        finished
    }
    #[cfg(test)]
    pub(crate) fn test_sample_speech(&self, synth: impl speak::Synthesizer, output: impl speak::AudioOutput) {
        *self.sample_queue.lock().unwrap() = Some(Speech::new(synth, output, self.agent_enabled.permit().unwrap()).queue);
    }
    #[cfg(test)]
    pub(crate) fn test_sample_says(&self, text: &str) -> Result<()> {
        self.sample_queue.lock().unwrap().as_ref().context("no sample queue")?.speak(text, "en").map(drop)
    }
    /// The watchdog cannot wait for a mutex held by the frozen live loop. Clone the
    /// session address and release it before opening a separate journal connection.
    pub(crate) fn record_diagnostic(&self, kind: &str, payload: Value) {
        let Some(session) = self.archive_session.try_lock().ok().and_then(|s| s.clone()) else {
            eprintln!("{kind} diagnostic not archived: session address unavailable");
            return;
        };
        let kind = kind.to_string();
        let worker_kind = kind.clone();
        let host_ns = capture::host_now_ns();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        // SQLite's normal writer timeout is 60 seconds. A freeze/forced Quit must
        // never wait on that same store. Sparse fault records get one independent
        // commit attempt, at most 250 ms on the watchdog; late work may finish if
        // the process stays alive. An unavailable store cannot archive its own failure.
        let spawned = std::thread::Builder::new().name("heimdall-diagnostic".into()).spawn(move || {
            let result = heimdall_archive::Journal::open(&session)
                .and_then(|journal| journal.event(&worker_kind, "heimdall", &[], host_ns, payload));
            let _ = tx.send(result);
        });
        if let Err(e) = spawned { eprintln!("{kind} diagnostic worker failed: {e}"); return; }
        match rx.recv_timeout(std::time::Duration::from_millis(250)) {
            Ok(Ok(())) => {},
            Ok(Err(e)) => eprintln!("{kind} diagnostic not archived: {e:#}"),
            Err(e) => eprintln!("{kind} diagnostic commit pending: {e}; recovery continues"),
        }
    }

    pub fn shutdown(&self) {
        self.drama3.stop();
        // Take and unlock before Drop joins synthesis. Only pipeline/tool worker
        // paths tear down speech; the UI callback touches the atomic latch only.
        self.voice_bank.interrupt();
        let queue = self.queue.lock().unwrap().take();
        drop(queue);
        let sample = self.sample_queue.lock().unwrap().take();
        drop(sample);
    }

}
#[async_trait]
impl agent::mcp::ToolHost for Tools {
    fn speak_replay(&self,text:&str,language:&str,id:&str,p:&agent::delivery::DeliveryPermit)->Result<String>{self.mcp_actions.speak(self,text,language,id,p)}
    fn speak_replay_now(&self,text:&str,language:&str,id:&str,p:&agent::delivery::DeliveryPermit,now:bool)->Result<String>{
        // MCP speak has no triggering delivery id, even while a user turn is open.
        // ---- dup1214 ---- its spoken record names the call (its action id): the chat's one row for it.
        // A line held on its way keeps it (`speech_policy::Provenance`).
        // Bug note 2026-12-15T02-53-07: the one task result its turn answers, when the relay's tools named it for these
        // words; never one in scope by chance.
        let provenance=super::speech_policy::Provenance { call: Some(crate::chat_history::speak_call(id)), answers: Self::take_speak_answers(p, text), ..super::speech_policy::Provenance::current() };
        provenance.scope(|| Self::with_setup_reply(None, || self.mcp_actions.speak_now(self,text,language,id,p,now)))
    }
    async fn screen_frames(&self,args:Value,p:&agent::delivery::DeliveryPermit)->Result<Value>{crate::mcp_frames::frames(self,args,p).await}
    async fn action(&self,name:&str,args:Value,id:&str,p:&agent::delivery::DeliveryPermit)->Result<String>{self.mcp_actions.action(self,name,args,id,p).await}
    async fn look(&self,app:Option<&str>,p:&agent::delivery::DeliveryPermit)->Result<Value>{crate::drawing::look(self,app,p).await}
    async fn computer(&self,args:Value,id:&str,p:&agent::delivery::DeliveryPermit)->Result<Value>{
        let (text,image)=self.mcp_actions.computer(self,args,id,p).await?;
        let mut content=vec![];
        if let Some(jpeg)=image{use base64::Engine as _;content.push(json!({"type":"image","data":base64::engine::general_purpose::STANDARD.encode(jpeg),"mimeType":"image/jpeg"}));}
        content.push(json!({"type":"text","text":text}));
        Ok(json!({"content":content}))
    }
    fn speak(&self, text: &str, lang: &str, permit: &agent::delivery::DeliveryPermit) -> Result<u64> {
        // Mac reply speech routing: taken before anything can return, so it never reaches a later line.
        let pin = super::speech_policy::NEXT_PIN.with(|n| n.borrow_mut().take());
        // Loki's private mode: Heimdall's `speak` while Loki is on air is held for his return (Loki's own lines pass).
        #[cfg(not(feature = "public"))]
        if crate::loki::heimdall_holds(text) { anyhow::bail!("HELD: Toby is talking with Loki, his private mode; your line is held and said when he switches back to you."); }
        let result = (|| -> Result<u64> {
        permit.check()?;
        // Evidence only: a failed write never costs Toby the line (1 Nov 00:17-00:21, three replies lost to "database
        // is locked"). Through the store's live writer, as `persist_send_context`.
        let session = self.archive_session.lock().unwrap().clone();
        if let Some(session) = session {
            // Drama 3's delivery tags (21 Nov): the record reads clean, the tagged line beside it.
            let clean = speak::drama3::without_delivery_tags(text);
            let mut payload = json!({"text":clean,"language":lang,"enabled":self.enabled.load(Ordering::Acquire)});
            if clean != text { payload["voiced"] = json!(text); }
            // Loki's own line is his record (it follows him to his archive, archive seal.rs); Heimdall's is the agent's.
            #[cfg(not(feature = "public"))]
            let by = if crate::loki::is_speaking() { "loki" } else { "agent" };
            #[cfg(feature = "public")]
            let by = "agent";
            if let Err(e) = crate::index::live_event(&session, "speak_back", by, &[], capture::host_now_ns(), payload) {
                eprintln!("speak_back not archived; the line is spoken anyway: {e:#}");
            }
        }
        anyhow::ensure!(self.enabled.load(Ordering::Acquire), "Speak Replies is off");
        let mut queue = self.queue.lock().unwrap();
        let retired = if queue.as_ref().is_some_and(|q| q.permit.check().is_err()) { queue.take() } else { None };
        let result = (|| -> Result<u64> {
        if queue.is_none() {
            // Job IDs restart at one in a replacement queue.
            {
                let mut playback = self.setup_playback.lock().unwrap();
                playback.jobs.clear();
                playback.heard = false;
            }
            *queue = Some(Speech::new(
                super::hold::HeldSynth { toby: self.toby.clone(), inner: self.reply_synth()? },
                // One voice at a time: agent speech and bank lines share the playback lock. Nothing starts while Toby
                // is talking (`hold`).
                super::hold::HeldOutput { inner: self.voice_bank.exclusive(speak::CoreAudioOutput), toby: self.toby.clone() },
                permit.clone(),
            ));
        }
        // In a call it plays quieter (bug note 2026-11-05T00-10-37); a call holds nothing (night 1127).
        self.apply_call_level();
        // His answer (a run his address by name woke) or the agent's `now`: a guest's voice never cuts it
        // (`answer_playing`). Read, not taken: `mcp_actions::Host::speak_now` clears it after the call.
        let addressed = self.speech_policy.addressed_now() || super::speech_policy::NEXT_URGENT.with(|n| n.get());
        // Loki's line (`loki::speaking_as`): his own stock voice is marked on it here, after every text change.
        #[cfg(not(feature = "public"))]
        let routed = crate::loki::speaking_voice().map(|v| crate::speech_voice::with_route(&v, text));
        #[cfg(feature = "public")]
        let routed: Option<String> = None;
        let id = permit.with(|| {
            let (q, said) = (queue.as_ref().unwrap(), routed.as_deref().unwrap_or(text));
            match pin {
                // A phone turn's line on the Mac's AirPods: on that device or nowhere (`speak::OutputPin`).
                Some((device, holds)) => q.speak_pinned(said, lang, device, holds),
                None => q.speak(said, lang),
            }
        })?;
        if addressed { self.addressed_jobs.lock().unwrap().insert(id); }
        // Drama 3's delivery tags (21 Nov) reach Jarvis through the queue; what Heimdall is recorded as saying is the
        // line without them, the tagged line kept beside it.
        let clean = speak::drama3::without_delivery_tags(text);
        // ---- t3native: journal (spoken: queued on the Mac; Speak Replies off or a failed queue records nothing) ----
        #[cfg(feature = "relay-only")]
        heimdall_journal::hook::spoken_voiced(&uuid::Uuid::new_v4().to_string(), &clean, text, lang, "mac");
        // Quiet hold (lane S): a notice run's line, recorded before any skip of it can be drained.
        if let Some(first_held) = super::speech_policy::NEXT_NOTICE.with(|n| n.take()) { self.speech_policy.notice_job(id, lang, permit, first_held); }
        crate::latency::speak_queued(); // Latency map (lab/latency).
        self.note_spoken(&clean);
        // Loki's line (`loki::speaking`): its job is his, its words never in Heimdall's speech bookkeeping.
        #[cfg(not(feature = "public"))]
        if crate::loki::is_speaking() { self.loki_jobs.lock().unwrap().insert(id); return Ok(id); }
        if let Some(route) = SETUP_REPLY.take() {
            if !agent::reply::is_silent(&clean) && !clean.trim().is_empty() {
                self.setup_playback.lock().unwrap().jobs.insert(id, (
                    route, self.agent_route_epoch.load(Ordering::Acquire), permit.clone(), clean.split_whitespace().count(),
                ));
            }
        }
        let origin=super::speech_policy::Provenance::current().origin;
        READ_REPLY.with(|r| crate::chat_read::bind_job(r.borrow().as_deref(),&origin,id,&clean));
        self.speech_text.lock().unwrap().insert(id,clean);
        Ok(id)
        })();
        drop(queue);
        if let Some(retired) = retired {
            // A held native synth must not stall the next MCP speech request.
            std::thread::spawn(move || drop(retired));
        }
        result
        })();
        if result.is_err() { if self.enabled.load(Ordering::Acquire) { self.speech_failed(); } else { *self.speech_status.lock().unwrap() = Some("Speech replies off".into()); } }
        result
    }

}
pub(super) const SPOKEN_MEMORY: std::time::Duration = std::time::Duration::from_secs(120);
/// The error `look` and the screenshot tool return while Seeing is off (`Tools::seeing_off_error` adds since when).
/// Bug notes 2026-11-10T15-35-42 and 2026-11-10T17-55-57: the old "screen capture is unavailable", returned as a
/// success, sent the agent and Toby hunting a capture fault three times on 10 Nov while Seeing had simply been
/// switched off at 09:48 and 17:30. It is an error now, and it says why. (22 Oct's rule kept the switch unnamed; the
/// agent could read it with `settings get seeing` anyway.)
pub const SCREEN_OFF: &str = "SEEING_OFF: no screenshot was taken because Seeing is switched off in Heimdall";

impl Tools {
    /// Seeing on or off, from the settings in force: off also keeps when (a launch with it off says "launch").
    pub(crate) fn set_screen_off(&self, off: bool, at_launch: bool) {
        let was = self.screen_off.swap(off, Ordering::AcqRel);
        let mut at = self.seeing_off_at.lock().unwrap();
        if !off { *at = None; }
        else if at_launch { *at = Some("launch".into()); }
        else if !was || at.is_none() { *at = Some(chrono::Local::now().format("%H:%M").to_string()); }
    }
    /// Toby's last 30 lines in the transcript (turns and pending), oldest first: what a `owner_asked` quote must be in
    /// (the `settings` tool, the `computer` tool).
    pub(crate) fn recent_user_lines(&self) -> Vec<String> {
        let snapshot = self.send_context.lock().unwrap().snapshot();
        let lines = snapshot.turns.iter().chain(&snapshot.pending).filter(|t| t.speaker.starts_with(decide::names::USER_LABEL));
        let mut lines: Vec<String> = lines.map(|t| t.text.clone()).collect();
        lines.drain(..lines.len().saturating_sub(30));
        lines
    }
    // ---- hands (re-review R1) ----
    /// His newest message came by a way that never turns hand actions on (the phone, a drop, a card, an edit).
    #[cfg(feature = "t3native")]
    pub(crate) fn hand_line_elsewhere(&self) {
        self.hand_ask.lock().unwrap().elsewhere(capture::host_now_ns());
    }
    // ---- end hands ----
    /// What the agent gets when it asks for the screen while Seeing is off.
    pub(crate) fn seeing_off_error(&self) -> String {
        let since = match self.seeing_off_at.lock().unwrap().as_deref() {
            Some("launch") => " (off since Heimdall started)".to_string(),
            Some(t) => format!(" (off since {t})"),
            None => String::new(),
        };
        format!("{SCREEN_OFF}{since}. Tell the user Seeing is off; turn it on with settings only if they ask.")
    }
}

/// The longest edge of a screenshot the agent receives (18 Oct: a 3456×2234 PNG went into its session as a 7.9 MB
/// line). The archive keeps the capture at full resolution.
pub(crate) const CONTEXT_EDGE_PX: u32 = 2000;
/// A context image at or under this size stays PNG (text stays crisp); larger ones go as JPEG.
const CONTEXT_PNG_BYTES: usize = 1_500_000;
const CONTEXT_JPEG_QUALITY: u8 = 90;

/// The image as the agent receives it: fitted to `CONTEXT_EDGE_PX` on its long edge, PNG when that stays within
/// `CONTEXT_PNG_BYTES`, JPEG otherwise. An upright image already within both limits passes through unchanged.
///
/// 14 Dec: a phone photo arrived sideways. `sips` keeps a camera's EXIF orientation (6, "rotate 90°") as the PNG's
/// `eXIf` chunk, and the re-encode below dropped it with the pixels still stored sideways; JPEG drops the same way.
/// So the orientation is applied to the pixels here, once, before the fit, and the result carries no orientation tag
/// (nothing downstream can turn it again). An image whose tag says turned never passes through with that tag.
pub(crate) fn context_attachment(png: Vec<u8>) -> Result<Attachment> {
    use image::ImageDecoder as _;
    let mut decoder = image::codecs::png::PngDecoder::new(std::io::Cursor::new(&png))?;
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut decoded = image::DynamicImage::from_decoder(decoder)?;
    let turned = orientation != image::metadata::Orientation::NoTransforms;
    decoded.apply_orientation(orientation);
    let long_edge = decoded.width().max(decoded.height());
    if !turned && long_edge <= CONTEXT_EDGE_PX && png.len() <= CONTEXT_PNG_BYTES {
        return Ok(Attachment { media_type: "image/png".into(), bytes: png });
    }
    let fitted = if long_edge > CONTEXT_EDGE_PX {
        decoded.resize(CONTEXT_EDGE_PX, CONTEXT_EDGE_PX, image::imageops::FilterType::Triangle)
    } else {
        decoded
    };
    let mut bytes = Vec::new();
    fitted.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)?;
    if bytes.len() <= CONTEXT_PNG_BYTES {
        return Ok(Attachment { media_type: "image/png".into(), bytes });
    }
    bytes.clear();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, CONTEXT_JPEG_QUALITY)
        .encode_image(&fitted.to_rgb8())?;
    Ok(Attachment { media_type: "image/jpeg".into(), bytes })
}

/// Shared voice/tool attachment path. CAS owns the durable bytes; temporary
/// private PNGs are removed only after every image and reference is archived.
pub(crate) fn archive_screenshot_action(
    journal: &heimdall_archive::Journal, action: &screen::Action, source: &str,
    utterance_ids: &[String], command_ns: u64,
) -> Result<(Vec<Attachment>, Vec<Value>)> {
    let mut images = Vec::with_capacity(action.shots.len());
    let mut captured = Vec::with_capacity(action.shots.len());
    let mut attached = std::collections::HashSet::new();
    for shot in &action.shots {
        let bytes = std::fs::read(&shot.path)?;
        // Camera and gaze (personal edition, night 1120): where Toby was looking, drawn as a thin blue ring and kept
        // with the evidence. No gaze then: the screenshot is unchanged.
        #[cfg(all(feature = "camera", not(feature = "public")))]
        let (bytes, attention) = match crate::gaze_tools::mark_screenshot(journal.root(), shot.display_id, shot.frame_ns, &bytes) {
            Some((marked, attention)) => (marked, Some(attention)),
            None => (bytes, None),
        };
        let id = journal.image(&bytes, "image/png")?;
        #[allow(unused_mut)]
        let mut reference = json!({"image_id":id,"command_host_ns":command_ns,"captured_host_ns":shot.frame_ns,"display_id":shot.display_id,"kind":shot.kind,"width":shot.width,"height":shot.height,"grab_latency_ns":shot.grab_latency_ns});
        #[cfg(all(feature = "camera", not(feature = "public")))]
        if let Some(a) = attention { reference["attention"] = a; }
        journal.event("screenshot", source, utterance_ids, shot.frame_ns, reference.clone())?;
        captured.push(reference);
        // A full-resolution frame replaces its display's phrase-time frame only when grabbed at about the same moment
        // (bug note 2026-10-25T21-31-53: a grab at the decision missed what he meant by "look at the screen").
        let preferred = shot.kind == screen::ShotKind::FullResolution || !action.shots.iter().any(|other|
            other.display_id == shot.display_id && other.kind == screen::ShotKind::FullResolution
                && !screen::full_resolution_is_late(other, action.trigger_ns));
        if preferred && attached.insert(id) {
            images.push(context_attachment(bytes)?);
        }
    }
    for shot in &action.shots { std::fs::remove_file(&shot.path)?; }
    Ok((images, captured))
}

/// What Toby heard of a turn (`Tools::told`): its `speak` lines and the reply as shown, each once; a skipped reply
/// (`None`) adds nothing.
pub(crate) fn told_text(spoken:&str,shown:Option<&str>)->String {
    let shown=shown.unwrap_or_default();
    if spoken.trim().is_empty()||shown.contains(spoken.trim()) {shown.to_owned()} else if shown.trim().is_empty()||spoken.contains(shown.trim()) {spoken.to_owned()} else {format!("{spoken}\n{shown}")}
}

/// Which catalog sources a harness/provider refresh should query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HarnessRefreshPlan {
    pub t3: bool,
    pub reload_opencode: bool,
    pub api: bool,
}

/// Maps a model selector row id (`""` when a picker submenu opens, `"relay"`, `"t3:<instance>"`,
/// `"t3:<instance>#custom"`, or an API provider id) to the catalog refreshes it triggers.
pub(crate) fn harness_refresh_plan(provider: &str, instances: &[ui::T3Instance]) -> HarnessRefreshPlan {
    if provider.is_empty() {
        return HarnessRefreshPlan { t3: true, reload_opencode: true, api: false };
    }
    if provider == "relay" || provider.starts_with(ui::T3_PROVIDER_PREFIX) {
        let reload_opencode = crate::custom_opencode::is_opencode_provider(provider, instances);
        return HarnessRefreshPlan { t3: true, reload_opencode, api: false };
    }
    HarnessRefreshPlan { t3: false, reload_opencode: false, api: true }
}

#[cfg(test)]
mod harness_refresh_tests {
    use super::*;

    fn inst(id: &str, driver: &str) -> ui::T3Instance {
        ui::T3Instance { instance: id.into(), name: id.into(), driver: driver.into(), models: vec![] }
    }

    #[test]
    fn refresh_plan_routes_t3_opencode_relay_and_api_providers() {
        let instances = vec![
            inst("opencode", "opencode"),
            inst("local_oc", "opencode"),
            inst("claudeAgent", "claudeAgent"),
            inst("codex", "codex"),
            inst("antigravity", "antigravity"),
        ];
        assert_eq!(harness_refresh_plan("", &instances), HarnessRefreshPlan { t3: true, reload_opencode: true, api: false });
        assert_eq!(harness_refresh_plan("t3:opencode", &instances), HarnessRefreshPlan { t3: true, reload_opencode: true, api: false });
        assert_eq!(harness_refresh_plan("t3:opencode#custom", &instances), HarnessRefreshPlan { t3: true, reload_opencode: true, api: false });
        assert_eq!(harness_refresh_plan("t3:local_oc", &instances), HarnessRefreshPlan { t3: true, reload_opencode: true, api: false });
        assert_eq!(harness_refresh_plan("t3:claudeAgent", &instances), HarnessRefreshPlan { t3: true, reload_opencode: false, api: false });
        assert_eq!(harness_refresh_plan("t3:codex", &instances), HarnessRefreshPlan { t3: true, reload_opencode: false, api: false });
        assert_eq!(harness_refresh_plan("t3:antigravity", &instances), HarnessRefreshPlan { t3: true, reload_opencode: false, api: false });
        assert_eq!(harness_refresh_plan("relay", &instances), HarnessRefreshPlan { t3: true, reload_opencode: false, api: false });
        assert_eq!(harness_refresh_plan("anthropic", &instances), HarnessRefreshPlan { t3: false, reload_opencode: false, api: true });
        assert_eq!(harness_refresh_plan("t3:opencode_2", &[]), HarnessRefreshPlan { t3: true, reload_opencode: true, api: false });
    }
}
/// The `heimdall.log` line for a plan usage-limit event: what happened, the line, the reset in local time and where it
/// came from (`header`, `body` or `none`), and whether it was already said in this window.
pub(crate) fn quota_log(v:&Value)->String {
    let event=match v["event"].as_str() {Some("limit")=>"limit hit",Some("warning")=>"five-hour window past 80%",_=>"event"};
    let reset=v["resets_at_ms"].as_i64().and_then(chrono::DateTime::from_timestamp_millis)
        .map(|t|t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_else(||"not stated".into());
    let mut out=format!("quota: {} {event}: \"{}\" · reset {reset} · source {}",v["provider"].as_str().unwrap_or("?"),v["line"].as_str().unwrap_or_default(),v["source"].as_str().unwrap_or("?"));
    if let Some(p)=v["used_percent"].as_f64() {out.push_str(&format!(" · {p}% used"));}
    if let Some(m)=v["window_minutes"].as_u64() {out.push_str(&format!(" · {m}-minute window"));}
    if let Some(c)=v["code"].as_str() {out.push_str(&format!(" · code {c}"));}
    if let Some(s)=v["status"].as_u64() {out.push_str(&format!(" · HTTP {s}"));}
    if v["repeat"]==true {out.push_str(" · already said this window");}
    out
}

