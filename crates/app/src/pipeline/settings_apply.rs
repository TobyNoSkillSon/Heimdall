//! Settings, the local inference engine and the menu's view of them: apply, save, retry, engine control, UI values.
use super::*;

/// ---- t3native ---- Whether this edition's app starts the local inference engine's manager and shows its state:
/// Heimdall T3 has no engine (review 20 Nov, F21).
pub(crate) const fn starts_engine() -> bool { !crate::edition::RELAY_ONLY }

#[cfg(all(feature = "public", target_os = "macos"))]
static CAMERA_CHOICES: std::sync::Mutex<Option<ui::Cameras>> = std::sync::Mutex::new(None);

impl Pipeline {
    #[cfg(all(feature = "public", target_os = "macos"))]
    pub(crate) fn update_camera_choices(&self, choices: &ui::Cameras) {
        *CAMERA_CHOICES.lock().unwrap_or_else(|e| e.into_inner()) = Some(choices.clone());
    }

    /// Only the live application starts ownership; replay/idle diagnostics and tests do not.
    pub fn start_inference_engine(&mut self) {
        // ---- t3native ---- Heimdall T3 has no local engine: no manager starts (review 20 Nov, F21).
        if !starts_engine() { return; }
        if !self.replay && self.inference_engine.is_none() {
            self.tools.engine_signal.store(1, Ordering::Release);
            // On only with the chosen precision on disk: Splash would download a missing one at its start.
            let (on, model, quant) = self.engine_startup();
            self.inference_engine = Some(crate::inference_engine::Manager::start(self.data.clone(), on, model, quant, self.session.clone()));
        }
    }
    #[cfg(test)]
    pub(crate) fn attach_test_engine(&mut self,manager:crate::inference_engine::Manager) {
        self.inference_engine=Some(manager);
    }
    pub fn request_engine_stop(&self) {
        if let Some(manager) = &self.inference_engine { manager.request_shutdown(); }
    }
    pub(crate) fn inference_engine_events(&mut self) {
        let updates: Vec<_> = self.inference_engine.as_ref().map(|m| m.events.try_iter().collect()).unwrap_or_default();
        for update in updates {
            if let ui::UiUpdate::Engine { state, .. } = &update {
                self.tools.engine_signal.store(if matches!(state,ui::EngineState::Ready|ui::EngineState::Idle) {2} else {1}, Ordering::Release);
                self.tools.engine_loading.store(matches!(state, ui::EngineState::Starting | ui::EngineState::Loading { .. }), Ordering::Release);
            }
            match update {
                ui::UiUpdate::Health(cue) => self.health_cue(Some(cue)),
                engine @ ui::UiUpdate::Engine { .. } => self.engine_receive(engine),
                other => self.ui(other),
            }
        }
        self.engine_download_events();
    }
    pub fn initial_ui(&self) {
        // API Providers: the added models at once; key checks and the catalog follow from the network.
        self.tools.api.set_settings(&self.settings);
        // ---- t3native ---- Heimdall T3 checks no provider key, keeps no ChatGPT token fresh and fetches no model
        // catalog: T3 owns models and accounts (review 20 Nov, F21).
        #[cfg(not(test))]
        if !self.replay && crate::api_providers::starts_providers() { self.tools.api.refresh(true); }

        if starts_engine() {
            let config = crate::inference_engine::Config::effective(&self.data).0;
            let starting = self.settings.engine_on && self.engine_ready(&config);
            self.engine_receive(config.update(&self.settings.engine_model, if starting { ui::EngineState::Starting } else { ui::EngineState::Off }, None, None));
        }
        self.ui(ui::UiUpdate::BugNotes(self.bugs.listed.clone()));
        self.ui(ui::UiUpdate::Settings(self.ui_settings_value()));
        self.ui(ui::UiUpdate::Identity(self.settings.identity.clone()));
        self.publish_decider();
        self.ui(ui::UiUpdate::Agent(ui::AgentState {
            harness: ui::Harness::Pi,
            session: ui::SessionState::Stopped,
        }));
        self.ui(ui::UiUpdate::Listen(ui::ListenState::NeedsSetup));
        self.send_speakers();
        self.runtime_settings_ui();
        // The voices (Phonon S's 25 presets) from the start: Setup's Voice step comes before the agent ever starts,
        // whose supervisor used to be the first to publish them (VM run 5 Nov: the grid was empty until a relaunch).
        self.tools.speech_voices.attach_ui(self.ui);
        self.ui(ui::UiUpdate::SpeechVoice(self.tools.speech_voices.ui_state()));
        crate::setup_wizard::load_consent(&self.settings);
        // ---- agent install ---- the agent asked the home folder too: a fresh profile it set up keeps its home (the
        // pointer, as Setup's Keep would), so no home page opens.
        let kept = crate::setup_wizard::agent_keeps_home(&self.settings, &heimdall_home::Env::current(), &heimdall_home::current());
        match crate::setup_wizard::first_launch(crate::edition::PUBLIC, self.settings.setup_requested, crate::setup_wizard::resume_step(&self.settings), || !kept && heimdall_home::current().needs_choice()) {
            Some(ui::SetupStep::Welcome) => self.ui(ui::UiUpdate::ShowSetup),
            Some(step) => self.ui(ui::UiUpdate::ShowSetupAt(step)),
            // ---- public-t3 ---- an alpha.2 profile after the update: Connect T3 Code alone, until it is done.
            None if crate::setup_wizard::update_setup_due(crate::edition::PUBLIC && crate::edition::RELAY_ONLY, &self.settings) => self.ui(ui::UiUpdate::ShowSetupUpdate),
            None => {}
        }
    }
    pub fn runtime_settings_ui(&self) {
        self.ui(ui::UiUpdate::RuntimeSettings(self.runtime_settings_value()));
    }
    /// What the menu shows for the app-owned settings (tiles, Recording, Reload).
    pub fn runtime_settings_value(&self) -> ui::RuntimeSettings {
        ui::RuntimeSettings {
            dry_run: self.menu_agent_off(),
            screen: self.settings.screen.ui(),
            seeing: !self.settings.screen_off,
            pending_reload: self.pending_reload.keys().cloned().collect(),
            setup_requested: self.settings.setup_requested,
            setup_done: !crate::setup_wizard::setup_unfinished(&self.settings),
        }
    }
    /// The menu's picture of the agent's choice again (the providers' selection and the settings), after a pick that
    /// was refused: the radio goes back to what runs.
    pub fn publish_settings(&self) {
        self.tools.api.publish();
        self.ui(ui::UiUpdate::Settings(self.ui_settings_value()));
    }
    /// The menu's Speaking and Launch at Login state.
    pub fn ui_settings_value(&self) -> ui::Settings {
        ui::Settings { speak_replies: self.settings.speak_replies, launch_at_login: self.settings.launch_at_login, voice_speed_percent: self.settings.voice_speed_percent,
            engine_thinking: self.settings.engine_thinking_level().into(), wake_sound: self.settings.wake_sound,
            engine_context: self.settings.engine_context.get(&self.settings.engine_model).copied(), background_model: self.settings.background_model.ui(),
            background_efforts: self.settings.background_efforts.iter().map(|e| e.ui()).collect(),
            task_models: self.settings.task_models.iter().filter_map(|m| m.ui()).collect(),
            background_off: crate::background_model::off_tasks(&self.settings.background_off),
            islands_shown: !self.settings.islands_hidden,
            islands_on_streams: self.settings.islands_on_streams, computer_control: self.settings.computer_control, islands_display: self.settings.islands_display_lock(), agent_relay: self.settings.agent_relay,
            agent_relay_model: self.settings.agent_relay_model.clone(), agent_relay_account: self.settings.agent_relay_account.clone(),
            agent_relay_efforts: self.settings.agent_relay_efforts.iter().map(|e| e.ui()).collect(), engine_added: self.settings.engine_added,
            relay_added: self.settings.relay_added || self.settings.agent_relay, collapsed: self.settings.collapsed_sections(), camera: self.settings.camera,
            camera_device: self.settings.camera_device.clone(), show_gaze: self.settings.show_gaze, eye_tracking: self.settings.eye_tracking, hand_bar: self.settings.hand_bar,
            #[cfg(not(feature = "public"))]
            loki_on_air: self.loki().is_some_and(|l| l.private()),
            #[cfg(feature = "public")]
            loki_on_air: false,
            // ---- night1130 accounts-routing ----
            background_all_off: self.settings.background_all_off, allowed_accounts: self.settings.allowed_accounts.clone() }
    }
    /// Seeing off (or the screen stream stopping): no frame stays in memory or can be attached later.
    pub fn clear_screen_frames(&mut self) {
        // The placeholder has no store: building one here held the live loop 2 s (26 Oct 23:01).
        self.screen_buffer = Arc::new(Mutex::new(screen::ScreenBuffer::idle()));
        // Held command frames go too: no decision after Seeing turned off attaches a frame captured before.
        self.screen_holds.clear();
    }
    /// Seeing on/off from the menu. The live loop owns the screen stream and starts or stops it.
    pub fn set_seeing(&mut self, on: bool) -> Result<()> {
        let mut next = self.settings.clone();
        next.screen_off = !on;
        self.apply_menu_settings(next)?;
        // A failed save is noted and retried; the live loop must still start or stop the stream.
        self.save_or_note();
        Ok(())
    }
    /// The Agent menu item reads the latch, never in-memory or file settings.
    pub fn menu_agent_off(&self) -> bool { self.tools.agent_enabled.stopped_for(agent::delivery::StopReason::Agent) }
    #[cfg(test)]
    pub(crate) fn test_persist_settings(&mut self) { self.replay = false; }
    #[cfg(test)]
    pub(crate) fn test_agent(&self) -> &AgentRuntime { self.agent.as_ref().unwrap() }
    pub(crate) fn lab_night_running(&self) -> bool { self.night.as_ref().is_some_and(|n| n.running()) }
    pub(crate) fn install_lab_night(&mut self, night: crate::night_runtime::Scheduler) { self.night = Some(night); }
    pub fn night_admission(&self, permit: bool) {
        if let Some(night) = &self.night { night.allow(permit); }
    }
}
/// A failure repeated within this window is counted, not noted again (`Pipeline::fail`).
pub(crate) const REPEAT_QUIET: std::time::Duration = std::time::Duration::from_secs(30);
impl Pipeline {
    pub fn listening_status(&self) {
        self.ui(ui::UiUpdate::Listen(ui::ListenState::Listening));
        for (component, line) in &self.menu_problems {
            self.ui(ui::UiUpdate::ComponentStatus { component: component.clone(), message: Some(line.clone()) });
        }
    }
    /// A failure. A part that could not start or keeps stopping is held under its own key until it runs again
    /// (each clears where that part comes back). A one-off error (one question, one write, one event) is journaled
    /// and noted, never held: held under "pipeline" it read "Listening interrupted" until relaunch (23 Oct).
    pub fn fail(&mut self, text: &str) {
        use super::menu_problem::{DECISIONS_STOPPED, SEEING_STOPPED, TRANSCRIPTION_STOPPED};
        self.failure = Some(text.into());
        // The same failure again within `REPEAT_QUIET` is counted, not noted again (its stop still applies below): on
        // 31 Oct 22:21-22:22 "Listen failed: evidence worker failed" was logged, journaled and shown 1,000+ times in 90 s.
        let repeat = match self.repeated_failure.as_mut() {
            Some((last, since, repeats)) if last == text && since.elapsed() < REPEAT_QUIET => {
                *repeats += 1;
                true
            }
            _ => false,
        };
        if !repeat {
            if let Some((last, _, repeats)) = self.repeated_failure.take().filter(|(_, _, n)| *n > 0) {
                eprintln!("{last} (and {repeats} more like it)");
            }
            self.repeated_failure = Some((text.into(), std::time::Instant::now(), 0));
        }
        // Only a real stop: the worker could not start or restart ("Listen: …"), or its restarts are used up. One
        // chunk's or source's error ("Listen failed: …") is noted, not held (review 23 Oct, finding 11: it read
        // "Transcription stopped. Turn Listening off and on" until the next speech).
        let held = if text.starts_with("Listen: ") || text == super::sources::TRANSCRIPTION_GAVE_UP { Some(("listen", TRANSCRIPTION_STOPPED)) }
            else if text.starts_with("Decisions:") { Some(("decision", DECISIONS_STOPPED)) }
            // The decider owner failed: held (not shown) until the next decision succeeds, while it recovers itself.
            else if text.starts_with("Decision failed") { Some(("decision", "Decision failed")) }
            else if text.starts_with("Speaker activation") { Some(("speakers", "Speakers unavailable")) }
            else if text.starts_with("Screen:") { Some(("screen", SEEING_STOPPED)) }
            else if text.starts_with("Capture:") { Some(("capture", "Capture unavailable")) }
            else if text.starts_with("archive pipeline stopped") { Some(("archive", "Archive paused")) }
            else { None };
        match held {
            Some((component, message)) => self.component_status_reason(component, Some(message.into()), Some(text)),
            None if repeat => {}
            None => crate::diagnostics::record(&self.evidence, "health", "heimdall", serde_json::json!({
                "component": "pipeline", "state": "error", "reason": text,
            })),
        }
        if !repeat {
            self.note_line(text);
        }
    }
    pub fn note_line(&mut self, text: &str) {
        let id = self.next_id;
        self.next_id += 1;
        self.ui(ui::UiUpdate::Transcript(ui::TranscriptLine {
            id,
            label: None,
            segments: vec![ui::Segment::Note(text.into())],
            is_final: true,
        }));
        eprintln!("{text}");
    }
    pub fn settings_result(&mut self, name: &str, error: Option<String>) {
        if self.pending_reload.get(name) != error.as_ref() {
            crate::diagnostics::record(&self.evidence, "health", "heimdall", serde_json::json!({"component":"settings", "setting":name, "state":if error.is_some(){"failed"}else{"recovered"}, "reason":error}));
        }
        if let Some(error) = error {
            self.note_line(&format!("{name}: {error}"));
            self.pending_reload.insert(name.into(), error);
        } else { self.pending_reload.remove(name); }
        self.runtime_settings_ui();
    }
    /// Settings read from settings.json. A stop field that differs from the value the
    /// app last persisted or accepted is fresh: Toby's explicit Off/On, ordered at the
    /// latch (closing synchronously) before anything else applies. A pending menu intent
    /// for that reason is newer and wins. The app's own writes are never fresh.
    pub fn apply_settings(&mut self, mut next: Settings) -> Result<()> {
        use agent::delivery::StopReason;
        next.validate()?;
        let file = (next.dry_run, next.paused);
        self.accept_file_stop(file);
        next.dry_run = self.tools.agent_enabled.stopped_for(StopReason::Agent);
        next.paused = self.tools.stopped_for(StopReason::Heimdall);
        let kept_off = computer_from_file(&self.settings, &mut next);
        hands_from_file(&self.settings, &mut next); // hands (n1122/gestures, review B7; re-review R2)
        self.applying_file = true;
        let applied = self.apply_menu_settings(next);
        self.applying_file = false;
        applied?;
        if !kept_off.is_empty() {
            eprintln!("settings: settings.json turned on {}; kept off: only the user's Control Apps click or the settings tool turns it on", kept_off.join(" and "));
            crate::diagnostics::record(&self.evidence, "settings_file", "heimdall:settings", serde_json::json!({"event":"computer_kept_off","keys":kept_off}));
            // The file is rewritten with the value in force, so a relaunch does not take the edit either.
            self.save_or_note();
            return Ok(());
        }
        // A value the latch did not take is rewritten, so relaunch starts from the effective intent.
        // A failed rewrite is retried by `persist_settings`; the settings above are applied either way.
        if (self.settings.dry_run, self.settings.paused) != file { self.save_or_note(); }
        Ok(())
    }
    pub(super) fn accept_file_stop(&mut self, file: (bool, bool)) {
        use agent::delivery::StopReason;
        if file.0 != self.persisted_stop.0 { self.tools.file_intent(StopReason::Agent, !file.0); }
        if file.1 != self.persisted_stop.1 { self.tools.file_intent(StopReason::Heimdall, !file.1); }
        self.persisted_stop = file;
    }
    /// Writes the effective stop intent (the latch), never a lagging in-memory value.
    /// An external stop change the watcher has not read yet is taken first, so this
    /// write cannot erase it. The stop value counts as persisted only once written.
    pub fn save_settings(&mut self) -> Result<()> {
        let path = self.data.join("settings.json");
        if !self.replay && path.exists() {
            if let Ok(file) = Settings::load(&path) { self.accept_file_stop((file.dry_run, file.paused)); }
        }
        let (generation, agent_off, heimdall_off) = self.tools.stop_snapshot();
        self.settings.delivery_generation = generation.agent;
        let mut saved = self.settings.clone();
        saved.delivery_generation = generation.agent;
        saved.dry_run = agent_off;
        saved.paused = heimdall_off;
        if !self.replay {
            if let Err(e) = saved.save(&path).and_then(|()| self.tools.intent_saved_in_settings(generation)) {
                self.save_failed = true;
                return Err(e);
            }
        }
        self.persisted_stop = (saved.dry_run, saved.paused);
        self.settings_saved = Some(self.settings.clone());
        self.save_failed = false;
        self.save_failure_noted = false;
        Ok(())
    }
    /// A live-loop save: the applied settings stay in memory, a failure is noted once
    /// and retried by `persist_settings` until the file matches. Never stops listening.
    /// True when the last successful save wrote exactly the settings in memory.
    pub(crate) fn settings_saved_match(&self) -> bool { self.settings_saved.as_ref() == Some(&self.settings) }
    pub fn save_or_note(&mut self) {
        if let Err(e) = self.save_settings() { self.note_save_failure(&e); }
    }
    pub fn note_save_failure(&mut self, e: &anyhow::Error) {
        self.component_status("settings-save", Some(format!("Settings save failed; retrying: {e:#}")));
        if !std::mem::replace(&mut self.save_failure_noted, true) { self.note_line(&format!("Settings save failed; retrying: {e:#}")); }
    }
    /// The settings tick: rewrites settings.json after a failed save, or while its stop
    /// value differs from the latch.
    pub fn persist_settings(&mut self) -> Result<()> {
        use agent::delivery::StopReason;
        let tools = &self.tools;
        if !self.save_failed && (tools.stopped_for(StopReason::Agent), tools.stopped_for(StopReason::Heimdall)) == self.persisted_stop { return Ok(()); }
        self.save_settings()
    }
    /// A processed Heimdall menu action (On/Off, setup's Allow All). The callback ordered
    /// the intent; settings follow the latch, which may already hold a newer one.
    pub fn heimdall_intent_processed(&mut self) -> Result<()> {
        use agent::delivery::StopReason;
        self.tools.menu_intent_processed(StopReason::Heimdall);
        self.settings.paused = self.tools.stopped_for(StopReason::Heimdall);
        self.save_settings()
    }
    /// Setup's permission requests finished (`RequestSystemAudio`): setup was requested. The On intent came
    /// earlier, at the click (`SetupAllowed`); settings follow the latch, which may hold a newer Off.
    pub fn setup_requested(&mut self) -> Result<()> {
        use agent::delivery::StopReason;
        self.settings.setup_requested = true;
        self.settings.paused = self.tools.stopped_for(StopReason::Heimdall);
        let saved = self.save_settings();
        // Setup's Allow page stops offering Allow All's actions on Continue.
        self.runtime_settings_ui();
        saved
    }
    /// True when settings.json carries a stop value the app has not accepted yet.
    pub fn stop_settings_fresh(&self, s: &Settings) -> bool {
        (s.dry_run, s.paused) != self.persisted_stop
    }
    /// Capture and screen owners are reconciled by the live loop. Every other setting
    /// shares this path with menu actions and file changes; the archive/session never closes.
    /// Stop fields only follow the latch here; this path never changes it.
    pub fn apply_menu_settings(&mut self, mut next: Settings) -> Result<()> {
        next.validate()?;
        // The public edition runs the decider its download at the chosen precision holds (V8 at 4 bits, V6 at 8 and 16).
        if let Some(m) = crate::settings::public_decider_model(next.decider_precision) { next.decider_model = m; }
        heimdall_archive::rerank::set_candidates(next.memory_rerank);
        crate::embeddings::publish_v2(next.embedding_v2.as_ref()); // ---- embedding v2 ---- applied on the embedding thread
        // A removed selection leaves nothing chosen (never another model). The agent's model and the engine are
        // independent (30 Oct): a pick in Agent ▸ Model never runs or stops the engine; the Engine tile and section do.
        next.normalize_agent_model();
        if next.agent_model.is_local() { next.engine_added = true; }
        if next.agent_relay { next.relay_added = true; }
        if next.engine_model != self.settings.engine_model && !next.engine_model.is_empty() {
            crate::inference_engine::Config::effective(&self.data).0.model(&next.engine_model)?;
        }
        // Agent on waits for its pre-flight (pipeline/resilience.rs): until the harness checks out, the agent
        // stays in its dry run whatever the latch, the file or another setting says.
        if self.agent_preflight_pending.is_some() {
            next.dry_run = true;
        }
        next.screen.normalize();
        let old = self.settings.clone();
        if old.launch_at_login != next.launch_at_login {
            let result=set_login(next.launch_at_login);
            self.settings_result("Launch at Login",result.err().map(|e|format!("{e:#}")));
        }
        self.settings = next;
        if old.engine_on != self.settings.engine_on || old.engine_model != self.settings.engine_model || old.engine_quant != self.settings.engine_quant {
            self.sync_engine(false);
        }
        // Decider ▸ precision or version (v6/v5): the running decider swaps to it (pipeline/decider.rs).
        let was = decide::precision::Pick::new(old.decider_model, old.decider_precision);
        if was != self.decider_pick() { self.decider_pick_changed(was); }
        self.tools.archive_floor.store(self.settings.free_space_floor_bytes, Ordering::Release);
        self.tools.set_screen_off(self.settings.screen_off, false);
        self.tools.voice_speed.store(self.settings.voice_speed_percent, Ordering::Release);
        if old.speech_voice != self.settings.speech_voice { self.tools.speech_voices.set_choice(self.settings.speech_voice.clone()); } // night 1022 menu
        // Speaking follows its own switch only: with Listening off the agent still talks.
        self.tools.enabled.store(self.settings.speak_replies, Ordering::Release);
        if !self.settings.speak_replies {
            self.tools.interrupt();
            self.tools.clear_speech_failures();
            if old.speak_replies { crate::remote::speaking_off_stop(); }
        }
        self.tools.speech_policy.set_cue_enabled(self.settings.wake_sound); // speech-policy (night 3)
        self.tools.speech_policy.set_speaking(self.settings.speak_replies);
        if old.islands_hidden != self.settings.islands_hidden { crate::islands::visibility::set(self.settings.islands_hidden) }
        self.tools.speech_policy.set_echo_cancel_off(self.settings.echo_cancel_off); // echo guard (23 Oct)
        crate::islands::streams::set(self.settings.islands_on_streams); // Show Islands on Streams: the floating islands
        // Control Apps: the computer tool reads this switch on every call. Turned on without Accessibility, macOS asks
        // (its own prompt) once; nothing asks while it stays off.
        heimdall_computer::gate::set_enabled(self.settings.computer_control);
        heimdall_computer::gate::set_clicks(self.settings.computer_clicks);
        // Off puts every window on the work screen back (the helper does it as its input closes).
        if !self.settings.computer_control && old.computer_control { heimdall_computer::workscreen::shutdown(); }
        // Review 20 Nov (S3): Seeing off mid-task puts every work-screen window back too (the work screen reads
        // windows as pictures, so it stops with Seeing; nothing stays on a display Toby cannot see).
        if self.settings.screen_off && !old.screen_off { heimdall_computer::workscreen::shutdown(); }
        if self.settings.computer_control && !old.computer_control && !heimdall_computer::trusted() && !cfg!(test) {
            heimdall_computer::request_access();
        }
        if old.islands_display != self.settings.islands_display { crate::islands::display::set(self.settings.islands_display_lock()) } // Islands Display (night 1107)
        if !self.settings.speak_replies && self.settings.drama3_residency == "speaking" && !self.tools.sample_holds_jarvis() {self.tools.drama3.stop();}
        if old.tts_backend != self.settings.tts_backend {
            self.tools.shutdown();
            *self.tools.tts_backend.lock().unwrap() = self.settings.tts_backend.clone();
        }
        if old.parakeet_backend != self.settings.parakeet_backend || old.turn_backend != self.settings.turn_backend {
            *self.listen_settings.lock().unwrap() = self.settings.clone();
            if let Some(worker) = &self.live_worker {
                let result = worker.reload_models();
                if let Err(e) = result { self.settings_result("Transcription Backend", Some(format!("{e:#}"))); }
            }
        }
        if old.agent_model != self.settings.agent_model || old.api_models != self.settings.api_models {
            self.tools.api.set_settings(&self.settings);
        }
        // The selected model's own settings (its context slider) are Pi's configuration too; its thinking level is not
        // (the running Pi takes a new level without a restart: `Command::Thinking`).
        let restart_view = |m: Option<&agent::provider::ApiModel>| m.map(|m| agent::provider::ApiModel { thinking: None, ..m.clone() });
        let model_changed = restart_view(old.selected_api_model()) != restart_view(self.settings.selected_api_model())
            // [menu lane] The local model's context budget is Pi's configuration too.
            || (self.settings.agent_model.is_local() && old.engine_context.get(&old.engine_model) != self.settings.engine_context.get(&self.settings.engine_model));
        crate::background_model::publish(&self.settings.background_model, &self.settings.background_off_now()); // night1130 accounts-routing
        self.settings.publish_accounts(); // night1130 accounts-routing
        crate::background_model::publish_efforts(&self.settings.background_efforts);
        crate::relay_catalog::publish_efforts(&self.settings.agent_relay_efforts);
        if self.settings.agent_relay && old.agent_relay_efforts != self.settings.agent_relay_efforts {
            self.tools.emergency.reconfigure_effort();
        }
        crate::background_model::publish_tasks(&self.settings.task_models);
        crate::background_model::publish_engine(self.settings.engine_on);
        crate::background_model::publish_fallback_paid(self.settings.background_fallback_paid);
        // A task turned off or given another model leaves the fallback's sign now, not at its next call.
        crate::background_fallback::refresh_routes();
        self.tools.emergency.set_cloud_fallback(self.settings.local_cloud_fallback); // ---- night1206 fallback ----
        // Claude Code subscription on or off is a change of agent like a model switch (docs/claude-relay.md).
        if old.dry_run != self.settings.dry_run || old.agent_model != self.settings.agent_model || model_changed || old.agent_relay != self.settings.agent_relay
            || (self.settings.agent_relay && (old.agent_relay_model != self.settings.agent_relay_model || old.agent_relay_account != self.settings.agent_relay_account)) {
            self.tools.interrupt();
            // A switch Toby asked for is confirmed once by the agent that completes it (bug note 2026-11-10T06-19-44):
            // the relay's first message says so (set before the restart, whose start builds it); the built-in agent
            // gets a wake right after its start.
            let switched = switch_label(&old, &self.settings);
            // Review 1111: Toby's own change is a menu click; the agent's settings tool and a settings.json edit are not.
            let by_toby = switched.is_some() && !self.applying_file && !crate::settings_tool::take_agent_set();
            if let Some((true, what)) = &switched { self.tools.emergency.switch_requested(what.clone(), by_toby); }
            let result = self.restart_agent();
            if let (Ok(()), Some((false, what))) = (&result, switched) {
                let tools = self.tools.clone();
                // Off this thread: the notice waits for the supervisor, which is starting the new agent.
                std::thread::spawn(move || {
                    let sent = tools.agent_enabled.permit().and_then(|permit| tools.notice(format!("{}{}", agent::notice::SWITCH_DONE, agent::now_ms()), agent::notice::switch_done_message(&what, by_toby), &permit));
                    if let Err(e) = sent { eprintln!("agent: the switch confirmation was not queued: {e:#}"); }
                });
            }
            // Agent back on: a first-run greeting that waited for it goes now (setup_wizard.rs).
            if result.is_ok() && self.settings.first_run_greeting_due {
                if let Some(agent) = self.agent.as_ref() { let _ = agent.barrier(); }
                self.greet_if_due();
            }
            self.settings_result("Agent Session", result.err().map(|e| format!("{e:#}")));
        }
        // Personalise: every reader of the names at once; the agent's prompt after its turn (a Pi reload with the
        // conversation kept, as `reload_me`), the recognizer's name bias on the next decode.
        if old.identity != self.settings.identity {
            crate::identity::publish(&self.settings.identity);
            self.ui(ui::UiUpdate::Identity(self.settings.identity.clone()));
            let change = crate::identity::change(&old.identity, &self.settings.identity);
            if change.names {
                // Agent off: nothing to reload; its next start fills in the names.
                if let Some(agent) = self.agent.as_ref().filter(|a| a.is_running() && !self.settings.dry_run && !self.menu_agent_off()) {
                    if let Err(e) = agent.reload(format!("now called {}, the user {}", self.settings.identity.name, self.settings.identity.user_name)) {
                        self.settings_result("Agent Session", Some(format!("{e:#}")));
                    }
                }
            }
            if change.asr {
                *self.listen_settings.lock().unwrap() = self.settings.clone();
            }
        }
        self.ui(ui::UiUpdate::Settings(self.ui_settings_value()));
        self.runtime_settings_ui();
        // Applied is applied: a journal error (writer down, below the disk floor) must not skip the caller's save.
        if let Err(e) = self.index.event("settings_applied", "heimdall", capture::host_now_ns(), &serde_json::json!({"settings":self.settings,"live_relay":self.tools.emergency.live_relay(),"pending":self.pending_reload.keys().collect::<Vec<_>>(),
            "from":if self.applying_file { "settings.json" } else { "Heimdall" }})) {
            eprintln!("settings: applied, journal entry failed: {e:#}");
        }
        Ok(())
    }
    /// The Microphone submenu's rows, kept for the `settings` tool's names.
    pub fn menu_microphones(&mut self, seen: &capture::MicrophoneState) -> ui::Microphones {
        let m = self.settings.microphones_ui(seen);
        self.menu_lists.0 = m.clone();
        m
    }
    /// The App Audio submenu's rows, kept for the `settings` tool's names.
    pub fn menu_apps(&mut self, heard: &[settings::HeardApp]) -> ui::AppAudio {
        let a = self.settings.app_audio_ui(heard);
        self.menu_lists.1 = a.clone();
        a
    }
    /// Camera ▸ the cameras connected now, as the menu last got them.
    pub fn menu_cameras(&self) -> ui::Cameras {
        #[cfg(all(feature = "camera", not(feature = "public")))]
        return crate::camera::listed();
        #[cfg(all(feature = "public", target_os = "macos"))]
        return CAMERA_CHOICES.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
        #[cfg(not(any(all(feature = "camera", not(feature = "public")), all(feature = "public", target_os = "macos"))))]
        ui::Cameras::default()
    }
    /// What the agent's `settings` tool reads (`crate::settings_tool`): the settings and the menu's lists.
    pub fn settings_view(&self) -> crate::settings_tool::View {
        let (engine, _) = crate::inference_engine::Config::effective(&self.data);
        let (relay_models, relay_accounts) = self.tools.relay_catalog.lists();
        crate::settings_tool::View {
            settings: self.settings.clone(),
            agent_off: self.menu_agent_off(),
            listening: !self.tools.stopped_for(agent::delivery::StopReason::Heimdall),
            microphones: self.menu_lists.0.clone(),
            apps: self.menu_lists.1.clone(),
            voices: self.tools.speech_voices.ui_state(),
            presets: self.tools.speech_voices.preset_names(),
            engine_models: engine.models.iter().map(|m| (m.id.clone(), m.label.clone())).collect(),
            relay_models,
            relay_accounts,
            data: self.data.clone(),
            recent_user: self.tools.recent_user_lines(),
            cameras: self.menu_cameras(),
        }
    }
    /// The phone's copy of the menu (remote_settings.rs): a new `settings` frame when a value it shows changed.
    pub fn phone_settings_tick(&self) {
        if crate::edition::PUBLIC { return; }
        crate::remote_settings::tick(
            || {
                let s = &self.settings;
                format!("{}|{}|{}|{}|{}|{:?}|{}|{}|{}|{}|{}|{:?}|{}", s.voice_speed_percent, s.speak_replies, s.screen_off, s.wake_sound, s.islands_hidden, s.agent_model,
                    s.engine_model, s.agent_relay, s.api_models.len(), self.menu_agent_off(), self.tools.stopped_for(agent::delivery::StopReason::Heimdall),
                    self.tools.speech_voices.choice(), self.tools.voice_now())
            },
            || self.settings_view(),
            || self.tools.voice_now(),
        );
    }
    /// The agent turned itself off (or the engine under it) with Toby's words: kept in the evidence and the log.
    pub fn record_agent_off(&self, key: &str, words: &str) {
        eprintln!("settings: the agent set {key} off; the user asked: {words:?}");
        crate::diagnostics::record(&self.evidence, "settings_tool", "heimdall:agent", serde_json::json!({"event":"agent_off","key":key,"owner_asked":words}));
    }
    pub fn retry_settings(&mut self) -> Result<()> {
        let names: Vec<_> = self.pending_reload.keys().cloned().collect();
        for name in names {
            match name.as_str() {
                "Transcription Backend" => { if let Some(worker) = &self.live_worker { worker.reload_models()?; } },
                "Launch at Login" => { let result=set_login(self.settings.launch_at_login); self.settings_result(&name,result.err().map(|e|format!("{e:#}"))); },
                "Agent Session" => { let result = self.restart_agent(); self.settings_result(&name, result.err().map(|e| format!("{e:#}"))); },
                _ => {},
            }
        }
        Ok(())
    }
    /// The agent's model has a new thinking level: a running agent takes it from its next request.
    pub(super) fn thinking_changed(&mut self) -> Result<()> {
        if let Some(agent) = self.agent.as_ref().filter(|a| a.is_running()) {
            agent.send(Command::Thinking(self.settings.clone()))?;
        }
        Ok(())
    }
    /// The agent restarts whatever Listening says: Listening off never stops it.
    pub(crate) fn restart_agent(&mut self) -> Result<()> {
        if self.agent.as_ref().is_some_and(AgentRuntime::is_running) {
            self.agent
                .as_ref()
                .unwrap()
                .send(Command::Restart(self.settings.clone()))?;
        } else {
            self.agent.take();
            self.agent = Some(AgentRuntime::start(
                self.settings.clone(),
                self.data.clone(),
                self.session.clone(),
                self.tools.clone(),
                self.ui,
            )?);
        }
        Ok(())
    }
}

/// A settings.json edit never turns Control Apps (`computer_control`) or its pointer clicks (`computer_clicks`) on: any
/// shell can write that file, and the deny list does not judge writes to it. Only Toby's click on Control Apps or the
/// `settings` tool turns Control Apps on (no words needed since bug note 2026-11-12T14-04-13); the file may turn them
/// off. Returns the keys kept off (`next` then holds the value in force).
pub(crate) fn computer_from_file(now: &Settings, next: &mut Settings) -> Vec<&'static str> {
    let mut kept = vec![];
    if next.computer_control && !now.computer_control {
        next.computer_control = false;
        kept.push("computer_control");
    }
    if next.computer_clicks && !now.computer_clicks {
        next.computer_clicks = false;
        kept.push("computer_clicks");
    }
    kept
}

// ---- hands (n1122/gestures, review B7; re-review R2) ----
/// `hand_bar_actions` is the session's: a settings.json revision, which cannot carry it, changes nothing in it.
pub(crate) fn hands_from_file(now: &Settings, next: &mut Settings) {
    next.hand_bar_actions = now.hand_bar_actions;
}
// ---- end hands ----

/// The switch a settings change makes that the agent must confirm (bug note 2026-11-10T06-19-44): `(true, what)` when
/// the relay completes it (relay mode on, or another relay model or account), `(false, what)` when the built-in agent
/// does (relay mode off, or another model). `what` names the model or account it now runs on. Agent on or off, or a
/// change while the agent is off, is no switch.
pub(crate) fn switch_label(old: &Settings, new: &Settings) -> Option<(bool, String)> {
    if old.dry_run || new.dry_run { return None; }
    let model = |s: &Settings| match &s.agent_model {
        agent::provider::AgentModel::Local => "the local model on this Mac".to_string(),
        agent::provider::AgentModel::Api { id, .. } => s.selected_api_model().map(|m| m.name.trim()).filter(|n| !n.is_empty()).unwrap_or(id).to_string(),
        agent::provider::AgentModel::Unchosen => "no model".to_string(),
    };
    if new.agent_relay {
        let moved = old.agent_relay_model != new.agent_relay_model || old.agent_relay_account != new.agent_relay_account;
        if old.agent_relay && !moved { return None; }
        let m = new.agent_relay_model.as_deref().unwrap_or("its default model");
        let account = new.agent_relay_account.as_deref().map(|a| format!(" on the {a} account")).unwrap_or_default();
        return Some((true, format!("{m}{account} ({})", crate::setup_wizard::relay_via(new.agent_relay_account.as_deref(), &new.relay_order))));
    }
    if old.agent_relay { return Some((false, format!("your built-in agent on {}", model(new)))); }
    (old.agent_model != new.agent_model).then(|| (false, model(new)))
}

#[cfg(test)]
mod switch_label_tests {
    use super::*;
    /// Bug note 2026-11-10T06-19-44: which settings changes are a switch the agent confirms, and who confirms it.
    #[test]
    fn a_requested_switch_is_named_and_a_plain_restart_is_not() {
        let base = Settings { dry_run: false, agent_relay: true, agent_relay_account: Some("claudeAgent_claude_code_2".into()), ..Default::default() };
        // 10 Nov 06:18: the relay moved to Toby's main account.
        let moved = Settings { agent_relay_account: Some("claudeAgent".into()), ..base.clone() };
        assert_eq!(switch_label(&base, &moved), Some((true, "its default model on the claudeAgent account (Claude Code via T3)".into())));
        let model = Settings { agent_relay_model: Some("claude-opus-5-5".into()), ..moved.clone() };
        assert_eq!(switch_label(&moved, &model).unwrap().1, "claude-opus-5-5 on the claudeAgent account (Claude Code via T3)");
        // Bug note 2026-12-03T18-42-25 (3 Dec 18:00:12): the relay moved to Antigravity on gemini-4-neon and the
        // handover said "antigravity account (Claude via T3)".
        let neon = Settings { agent_relay_account: Some("antigravity".into()), agent_relay_model: Some("gemini-4-neon".into()), ..model.clone() };
        assert_eq!(switch_label(&model, &neon).unwrap().1, "gemini-4-neon on the antigravity account (Antigravity via T3)");
        assert_eq!(crate::setup_wizard::relay_via(Some("codex_2"), &[]), "Codex via T3");
        assert_eq!(crate::setup_wizard::relay_via(None, &[]), "Claude Code via T3", "no account: the edition's first driver");
        assert_eq!(crate::setup_wizard::relay_via(None, &["antigravity".into()]), "Antigravity via T3", "no account: the relay order's first");
        assert_eq!(crate::setup_wizard::relay_via(Some("opencode"), &[]), "OpenCode via T3", "OpenCode has its Setup row since the Custom provider");
        assert_eq!(crate::setup_wizard::relay_via(Some("kimi"), &[]), "kimi via T3", "a harness Setup has no row for, by its account");
        // Relay mode on, and back off to the built-in agent.
        let pi = Settings { agent_relay: false, ..base.clone() };
        assert!(switch_label(&pi, &base).is_some_and(|(relay, _)| relay));
        assert!(switch_label(&base, &pi).is_some_and(|(relay, what)| !relay && what.starts_with("your built-in agent on ")));
        // Another built-in model.
        let other = Settings { agent_model: agent::provider::AgentModel::Api { provider: "anthropic".into(), id: "claude-opus-5-5".into() }, ..pi.clone() };
        // Named as the menu names it when the model is added, else by its id.
        assert!(switch_label(&pi, &other).is_some_and(|(relay, what)| !relay && (what == "claude-opus-5-5" || what.contains("Opus"))));
        // Nothing switched, Agent on or off, or a change while the agent is off: the quiet rule stands.
        assert_eq!(switch_label(&base, &base), None);
        assert_eq!(switch_label(&pi, &Settings { dry_run: true, ..other.clone() }), None);
        assert_eq!(switch_label(&Settings { dry_run: true, ..pi.clone() }, &other), None);
        assert!(agent::notice::switch_done_message("claude-opus-5-5", true).contains("Confirm it to them once"));
        // Review 1111: the agent's own change is confirmed without saying Toby asked.
        let own = agent::notice::switch_done_message("claude-opus-5-5", false);
        assert!(own.contains("Confirm it to them once") && !own.contains("Toby asked"), "{own}");
        assert!(agent::notice::restart_message(0).contains("Don't do anything unless Toby talks to you"), "a plain restart stays quiet");
    }
}

#[cfg(test)]
mod t3_start_tests {
    use super::*;
    /// ---- t3native ---- Review 20 Nov (F21): Heimdall T3 starts no provider key checks, no ChatGPT token keeper, no
    /// model catalog fetch and no inference-engine manager, and shows no engine state; the other editions start them
    /// as before.
    #[test]
    fn heimdall_t3_starts_no_providers_and_no_engine() {
        assert_eq!(starts_engine(), !crate::edition::RELAY_ONLY);
        assert_eq!(crate::api_providers::starts_providers(), !crate::edition::RELAY_ONLY);
        if !crate::edition::RELAY_ONLY { return; }
        let t = tempfile::tempdir().unwrap();
        let mut a = Pipeline::new(t.path().join("data"), t.path().join("models"), Settings::default(), None, true).unwrap();
        a.start_inference_engine();
        assert!(a.inference_engine.is_none(), "no engine manager");
        a.hooks.ui.lock().unwrap().clear();
        a.initial_ui();
        assert!(!a.hooks.ui.lock().unwrap().iter().any(|u| matches!(u, ui::UiUpdate::Engine { .. })), "no engine state at start");
    }
}
