//! UI actions from the menu, island and windows (`ui::UiAction`).
use super::*;

impl Pipeline {
    /// One UI action. Whatever it changed in `settings` is in settings.json when it returns (24 Nov: Speaking ▸ Phonon
    /// stayed in memory only, because the speech-voice branch returned before the save, and the 01:03 install restart
    /// loaded Drama 3 again). Branches that return early save through here; a branch that already saved is not
    /// written twice.
    pub fn action(&mut self, a: ui::UiAction) -> Result<()> {
        let before = self.settings.clone();
        let result = self.handle_action(a);
        if self.settings != before && !self.settings_saved_match() { self.save_or_note(); }
        result
    }
    fn handle_action(&mut self, a: ui::UiAction) -> Result<()> {
        // Typed "bad suggestion" or "irrelevant" just after a suggestion card: feedback for the suggester, not a message
        // to the agent (suggest.rs).
        // Loki's private mode: while Loki is on air a typed message is his; Heimdall, the suggester and the chat never
        // see it (loki/mod.rs).
        #[cfg(not(feature = "public"))]
        if let ui::UiAction::AgentWindow(ui::AgentWindowAction::Send { text, .. }) = &a {
            if let Some(l) = self.loki().filter(|l| l.private()) {
                // A typed return ("back to Heimdall", "Heimdall, what's next") switches as the spoken one does; an
                // address with more words then goes on to Heimdall as his typed message.
                if let crate::loki::route::Route::ToHeimdall { forward } = l.route(&decide::names::current().assistant, text) {
                    if l.to_heimdall("switch")? { self.loki_switched(&l, false); }
                    #[cfg(not(test))]
                    crate::loki::notch::push();
                    if !forward { return Ok(()); }
                } else {
                    // His session can't take it: said on the island, never lost quietly.
                    if l.typed(text) { if !self.settings.dry_run { self.ui(ui::UiUpdate::AgentSent); } } else { self.loki_not_heard(); }
                    #[cfg(not(test))]
                    crate::loki::notch::push();
                    return Ok(());
                }
            }
        }
        match a {
            // Setup's own actions (setup_wizard.rs).
            a @ (ui::UiAction::SetupOpened | ui::UiAction::ChooseHome(_) | ui::UiAction::ConfirmHomeMove | ui::UiAction::KeepHome
                | ui::UiAction::SetupDone | ui::UiAction::SetupAt(_) | ui::UiAction::ConnectT3 | ui::UiAction::WriteHarnessMcp(_) | ui::UiAction::SetupT3Help(..) | ui::UiAction::SetupT3Retry | ui::UiAction::SetupT3Login(_) | ui::UiAction::InstallT3 | ui::UiAction::InstallVella | ui::UiAction::InstallArsenal
                | ui::UiAction::SetHarnessAutonomy(_)) => {
                for update in crate::setup_wizard::action(self, a) { self.ui(update); }
                return Ok(());
            }
            // The island's word that promised files never landed, for a drop with no place held (drop_reserve.rs): nothing
            // to send.
            ui::UiAction::Dropped(d) if d.items.is_empty() => return Ok(()),
            // Loki's private mode (pipeline/loki.rs): a drop goes to Loki as his typed message; drawing mode's Send is
            // refused (Loki takes words only, and Heimdall's next wake must not carry it). Promised files hold no place
            // for him: they go to him when they land, and those already landed go now.
            #[cfg(not(feature = "public"))]
            ui::UiAction::DropPromised { at_ms } if self.loki().is_some_and(|l| l.private()) => {
                if let Some(d) = crate::drop_reserve::promises().release(at_ms).filter(|d| !d.items.is_empty()) { self.loki_drop(None, d); }
                return Ok(());
            }
            #[cfg(not(feature = "public"))]
            ui::UiAction::DrawingSent(_) if self.loki().is_some_and(|l| l.private()) => { self.loki_refuse_drawing(); return Ok(()); }
            #[cfg(not(feature = "public"))]
            ui::UiAction::Dropped(d) if self.loki().is_some_and(|l| l.private()) => { self.loki_drop(None, d); return Ok(()); }
            #[cfg(not(feature = "public"))]
            ui::UiAction::TypedWithDrop { text, dropped } if self.loki().is_some_and(|l| l.private()) => { self.loki_drop(Some(text), dropped); return Ok(()); }
            // Drawing mode's Send: attached to the pending utterance, never a wake (drawing.rs).
            ui::UiAction::DrawingSent(shot) => return self.attach_marked(shot),
            // Setup ▸ Arsenal ▸ Use it or Not now: the bridge Pi's extension registers; a running agent restarts to take it.
            ui::UiAction::SetArsenal(on) => {
                let home = heimdall_home::Env::current().user_home;
                let found = crate::setup_wizard::find_arsenal(&t3::install::app_dirs(&home));
                if crate::setup_wizard::set_arsenal(&mut self.settings, on, found.as_ref()) {
                    self.save_or_note();
                    if self.agent.as_ref().is_some_and(|a| a.is_running()) { self.restart_agent()?; }
                }
                self.ui(ui::UiUpdate::ArsenalSetup(crate::setup_wizard::current_arsenal(ui::T3Install::Idle, &self.settings)));
                return Ok(());
            }
            // Setup left the listening page / Getting ready's Retry (model_downloads.rs).
            ui::UiAction::StartModelDownloads => { self.start_model_downloads(); return Ok(()); }
            ui::UiAction::RetryModelDownloads => { self.retry_model_downloads(); return Ok(()); }
            // Getting ready's fixes (setup_ready.rs).
            ui::UiAction::CheckAgent => { self.recheck_agent(); return Ok(()); }
            ui::UiAction::RetryVoice => {
                let route = self.tools.speech_voices.route();
                let key = self.heimdall_voice.key(&self.tools, &route);
                self.heimdall_voice.retry.remove(&key);
                self.phonon_tried = false;
                self.heimdall_voice_tick();
                self.setup_ready_tick();
                return Ok(());
            }
            // A drop onto the notch: held for his words, or alone after a few seconds (drops.rs).
            ui::UiAction::Dropped(d) => return self.dropped(d),
            // Files only promised (Photos, Mail): their place is held from the drop, and they are screened and described
            // on their own thread when they land (drop_reserve.rs).
            ui::UiAction::DropPromised { at_ms } => return self.reserve_promised(at_ms),
            // Their files, when main.rs's callback did not take them on the main thread first (it always does in the
            // app): the same table decides, and they never become a drop of their own unless no place was ever held.
            ui::UiAction::PromisedFiles(d) => {
                use crate::drop_reserve::{self as r, Fulfil};
                match r::promises().fulfil(&d) {
                    Fulfil::Taken => {}
                    Fulfil::Late => r::notice(self.ui, r::TOO_LATE),
                    Fulfil::Ordinary => return self.handle_action(ui::UiAction::Dropped(d)),
                }
                return Ok(());
            }
            // The open pull-down's composer sent with a drop attached: his typed words and the drop as one message
            // (drops.rs), the same delivery as a notch drop's, so Pi and the relay take it alike.
            ui::UiAction::TypedWithDrop { text, dropped } => return self.typed_with_drop(text, dropped),
            // Persona mode at the notch (persona/notch.rs): Back ends the mode; his typed words go to the persona.
            #[cfg(not(feature = "public"))]
            ui::UiAction::PersonaEnd => {
                let c = self.persona();
                match &c {
                    Some(c) if c.active().is_some() => { c.end("the notch's Back"); }
                    // Loki's panel shares the persona's (loki/notch.rs): its Back returns to Heimdall.
                    _ => if let Some(l) = self.loki().filter(|l| l.private()) {
                        match l.to_heimdall("switch") { Ok(true) => self.loki_switched(&l, false), Ok(false) => {}, Err(e) => eprintln!("loki: Back did not return: {e:#}") }
                    },
                }
                crate::persona::notch::push_with(c.as_deref());
            }
            #[cfg(not(feature = "public"))]
            ui::UiAction::PersonaTyped(text) => {
                let persona_live = self.persona().is_some_and(|c| c.active().is_some());
                match self.persona() {
                    Some(c) if c.hear(&text) => { self.persona_sent(); }
                    // Loki's composer: his typed words go to him while he is on air.
                    _ if !persona_live && self.loki().is_some_and(|l| l.private()) => { if let Some(l) = self.loki() { if !l.typed(&text) { self.loki_not_heard() } crate::persona::notch::push(); } }
                    // The mode ended meanwhile: the words go to Heimdall as typed.
                    _ => if let Some(runtime) = self.agent.as_ref() { runtime.window_action(ui::AgentWindowAction::Send { text, steer: false })?; },
                }
            }
            ui::UiAction::NotchOpened(id) => {
                if let Some(at) = id.as_deref().and_then(crate::chat_read::visible_time) {
                    crate::remote::mark_chat_read(at, "mac_notch");
                }
                return Ok(());
            }
            // ---- Night 1022 [notch]: a turn pulled out of the notch becomes floating document islands
            // (`islands::nudge::pull_out_turn`: its reply and its notes, 23 Oct, in the islands folder's docs/, viewer
            // islands from the notch). The islands host's folder (a lab Heimdall's own); no host, nothing is written.
            ui::UiAction::PullOut { text, notes } => {
                let Some(host) = crate::islands::host() else {
                    eprintln!("island: nothing pulled out of the notch: Floating Islands are not running in this Heimdall");
                    return Ok(());
                };
                let notes: Vec<_> = notes.iter().filter_map(|id| {
                    let found = crate::chat_history::note_detail(id);
                    if found.is_none() { eprintln!("island: note {id} is no longer kept; it was not pulled out"); }
                    found
                }).collect();
                let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
                match crate::islands::nudge::pull_out_turn(&host.root, &text, &notes, ms, &ui::load_attachment) {
                    Ok(kept) => for (id, path) in kept { eprintln!("island: pulled out of the notch as {id} ({})", path.display()) },
                    Err(e) => eprintln!("island: could not pull the turn out of the notch: {e:#}"),
                }
                return Ok(());
            }
            // ---- end night 1022 [notch]
            ui::UiAction::Island(r) => {
                crate::diagnostics::record(&self.evidence, "island_report", "heimdall", match r {
                    ui::IslandReport::Shown { id, phase, kind, label, waited_ms } => serde_json::json!({"event":"shown","cue_id":id,"phase":phase,"kind":kind,"label":label,"waited_ms":waited_ms}),
                    ui::IslandReport::Cut { id, phase, kind, label, shown_ms, minimum_ms, why } => serde_json::json!({"event":"cut","cue_id":id,"phase":phase,"kind":kind,"label":label,"shown_ms":shown_ms,"minimum_ms":minimum_ms,"why":why}),
                    ui::IslandReport::Left { id, phase, kind, shown_ms, why } => serde_json::json!({"event":"left","cue_id":id,"phase":phase,"kind":kind,"shown_ms":shown_ms,"why":why}),
                });
                // Visibility telemetry never changes settings or refreshes UI.
                return Ok(());
            }
            // The menu-settings path, like every other tile: persisted, and the engine manager follows the change.
            ui::UiAction::SetEngine(on) => {
                let unchanged=self.settings.engine_on==on;
                // The tile only runs or stops the engine; the agent's model never changes with it (28 Oct 17:26: it
                // switched the agent to the local model and left it waiting while a 27B loaded). Running it lists it.
                let mut next = self.settings.clone(); next.engine_on = on; if on { next.engine_added = true; } self.apply_menu_settings(next)?;
                // A click is explicit intent, including Retry while saved intent stays On.
                // Missing weights never start it (Splash would download them): the tile says so instead.
                if unchanged { self.sync_engine(true); }
            }
            // Toby's own words (the island's "Switch to the local model?" Yes, the `settings` tool): the agent on that
            // engine model; a precision not on this Mac downloads first, then is selected (pipeline/engine_models.rs).
            ui::UiAction::SelectEngineModel(id) => self.select_engine_model(id)?,
            // The Engine section's quick-pick: that precision loads; the agent keeps its model.
            ui::UiAction::LoadEngineModel { id, quant } => self.load_engine_model(id, quant)?,
            // Agent ▸ Model ▸ This Mac ▸ Local Splash Engine, confirmed: the agent on whatever the engine has loaded (it
            // waits while nothing is). The engine stays as it is (30 Oct: the agent's picker manages no local model).
            ui::UiAction::SelectLocalAgent => {
                if self.settings.agent_model.is_local() && !self.settings.agent_relay { return Ok(()); }
                let mut next = self.settings.clone();
                next.agent_model = agent::provider::AgentModel::Local;
                next.agent_relay = false;
                next.engine_added = true;
                self.apply_menu_settings(next)?;
            }
            // Decider ▸ a precision confirmed, or Setup's choice: the decider hot-swaps to it (pipeline/decider.rs). A key
            // this build does not offer, or the one already chosen, changes nothing and the menu is told what holds.
            ui::UiAction::SetDeciderPrecision(key) => {
                // [night1208-ui] Decider version picker (bug note 2026-12-07T14-57-40): the personal menu's rows are
                // versions ("v9", "v8"); a version key sets the version (and V8's one shipped precision) in one swap.
                if let Some(pick) = super::decider::version_pick(&key, self.settings.decider_precision) {
                    if pick == self.decider_pick() { self.publish_decider(); return Ok(()); }
                    let mut next = self.settings.clone();
                    next.decider_model = pick.model;
                    next.decider_precision = pick.precision;
                    self.apply_menu_settings(next)?;
                } else {
                match decide::precision::Precision::from_key(&key).filter(|p| *p != self.settings.decider_precision) {
                    Some(p) => {
                        let mut next = self.settings.clone(); next.decider_precision = p; self.apply_menu_settings(next)?;
                        // The public edition: a precision not on this Mac downloads (it loads when it lands).
                        self.decider_precision_chosen(p);
                    }
                    None => { self.publish_decider(); return Ok(()); }
                }
                }
            }
            // The decider's version (the `settings` tool): it hot-swaps like a precision change (pipeline/decider.rs).
            ui::UiAction::SetDeciderModel(key) => {
                match decide::precision::DeciderModel::from_key(&key).filter(|m| *m != self.settings.decider_model) {
                    Some(m) => { let mut next = self.settings.clone(); next.decider_model = m; self.apply_menu_settings(next)?; }
                    None => { self.publish_decider(); return Ok(()); }
                }
            }
            // A section's header folded or opened: the whole folded list, kept for the next launch. Every press gets
            // exactly one echo (the menu holds its own list until each press it sent is answered), an unchanged list too.
            ui::UiAction::SetSectionsCollapsed(sections) => {
                let mut next = self.settings.clone();
                next.menu_collapsed = sections.iter().map(|s| s.key().to_string()).collect();
                if next.menu_collapsed == self.settings.menu_collapsed { self.publish_settings(); return Ok(()); }
                self.apply_menu_settings(next)?;
            }
            // Add Provider ▸ Local Splash Engine: listed under This Mac, nothing else. The engine stays as it was and the
            // agent keeps its model (28 Oct 17:26: this used to be `SetEngine(true)`, which switched the agent).
            ui::UiAction::AddBuiltInEngine => {
                if self.settings.engine_added { return Ok(()); }
                let mut next = self.settings.clone(); next.engine_added = true; self.apply_menu_settings(next)?;
            }
            // Providers ▸ Local Splash Engine ▸ Remove: off This Mac and back in Add Provider, the engine stopped (its
            // weights stay). Refused while the local model is the agent's: the menu is told what is true.
            ui::UiAction::RemoveBuiltInEngine => {
                if self.settings.agent_model.is_local() && !self.settings.agent_relay { self.publish_settings(); return Ok(()); }
                let mut next = self.settings.clone(); next.engine_added = false; next.engine_on = false; self.apply_menu_settings(next)?;
                self.sync_engine(true);
            }
            // The engine's precisions (pipeline/engine_models.rs). The menu sends SetEngineQuant before
            // SelectEngineModel on Confirm, and asks before DeleteEngineModel.
            ui::UiAction::SetEngineQuant { id, quant } => self.set_engine_quant(id, quant)?,
            ui::UiAction::DownloadEngineModel { id, quant, then_select } => self.download_engine_model(id, quant, then_select)?,
            ui::UiAction::CancelEngineDownload { id } => self.cancel_engine_download(&id),
            ui::UiAction::DeleteEngineModel { id, quant } => self.delete_engine_model(id, quant)?,
            // Add Provider's and Setup's "Claude Code subscription": the relay is added as a provider, its row joins Agent ▸
            // Model; the agent keeps its model until Toby picks the relay there (30 Oct 01:15).
            // An agent with nothing chosen (Setup's Claude Code tile on a blank start) becomes the relay at once.
            ui::UiAction::ClaudeViaT3 => {
                let adopt = !self.settings.agent_model.is_chosen() && !self.settings.agent_relay;
                if self.settings.relay_added && !adopt { self.publish_settings(); return Ok(()); }
                let mut next = self.settings.clone();
                next.relay_added = true;
                next.agent_relay |= adopt;
                self.apply_menu_settings(next)?;
            }
            // Providers ▸ Claude Code subscription ▸ Remove: back in Add Provider. Refused while it is the agent.
            ui::UiAction::RemoveClaudeViaT3 => {
                if self.settings.agent_relay || !self.settings.relay_added { self.publish_settings(); return Ok(()); }
                let mut next = self.settings.clone();
                next.relay_added = false;
                self.apply_menu_settings(next)?;
            }
            // Agent ▸ Model ▸ Claude Code subscription, confirmed: the relay answers for the agent; `agent_model` stays for
            // when it ends.
            ui::UiAction::SelectAgentRelay => {
                if self.settings.agent_relay { return Ok(()); }
                let mut next = self.settings.clone();
                next.agent_relay = true;
                self.apply_menu_settings(next)?;
            }
            // Agent ▸ Model ▸ Claude Code subscription ▸ a model, confirmed: the relay on that T3 model (a running relay moves to it).
            // A pick, so it is the agent from now on.
            // ---- Loki, Heimdall's private mode (loki/mod.rs, pipeline/loki.rs) ----
            #[cfg(not(feature = "public"))]
            ui::UiAction::ToggleLoki => self.loki_toggle(),
            #[cfg(not(feature = "public"))]
            ui::UiAction::SelectLokiModel(model) => {
                if self.settings.private_agent_model == model { return Ok(()); }
                let mut next = self.settings.clone();
                next.private_agent_model = model;
                // His account goes with his model: Automatic within its provider.
                next.private_agent_account = None;
                self.apply_menu_settings(next)?;
                self.loki_configure();
            }
            #[cfg(not(feature = "public"))]
            ui::UiAction::SetLokiEnabled(on) => {
                if self.settings.private_agent == on { return Ok(()); }
                let mut next = self.settings.clone();
                next.private_agent = on;
                self.apply_menu_settings(next)?;
            }
            #[cfg(not(feature = "public"))]
            ui::UiAction::SelectLokiVoice(voice) => {
                if self.settings.private_agent_voice == voice { return Ok(()); }
                let mut next = self.settings.clone();
                next.private_agent_voice = voice;
                self.apply_menu_settings(next)?;
                // His next line is said in it (`Loki::voice`), no restart.
                self.loki_configure();
            }
            ui::UiAction::SetupT3Pick { account, model, background } => {
                if !crate::edition::PUBLIC || !crate::edition::RELAY_ONLY ||
                    !self.tools.relay_catalog.setup_routes().iter().any(|(a,m,_)| a == &account && m == &model) { return Ok(()); }
                let pick = if background {
                    ui::UiAction::SetBackgroundModel { provider: format!("t3:{account}"), id: model }
                } else {
                    ui::UiAction::SelectRelayRoute { account, model: Some(model) }
                };
                self.action(pick)?;
                crate::setup_wizard::note_relay(self);
                self.ui(ui::UiUpdate::T3Setup(crate::setup_wizard::current_t3(ui::T3Install::Idle)));
            }
            ui::UiAction::SelectRelayModel(model) => {
                if self.settings.agent_relay && self.settings.agent_relay_model.as_deref() == Some(model.as_str()) { return Ok(()); }
                let mut next = self.settings.clone();
                next.agent_relay = true;
                // ---- t3native ---- a model another T3 agent offers moves the account with it (Agent and Model).
                if crate::edition::RELAY_ONLY { next.agent_relay_account = self.tools.relay_catalog.account_for(&model, next.agent_relay_account.as_deref()); }
                next.agent_relay_model = Some(model);
                self.apply_menu_settings(next)?;
            }
            // Agent ▸ Model ▸ Claude Code subscription ▸ an account, confirmed: the relay on that T3 Claude instance (`None`:
            // Automatic); it keeps its model, and a running relay moves to the account (settings_apply.rs).
            ui::UiAction::SelectRelayAccount(account) => {
                if self.settings.agent_relay && self.settings.agent_relay_account == account { return Ok(()); }
                let mut next = self.settings.clone();
                next.agent_relay = true;
                // ---- t3native ---- an account that does not offer the chosen model runs its own first model.
                if crate::edition::RELAY_ONLY {
                    if let (Some(a), Some(m)) = (account.as_deref(), next.agent_relay_model.as_deref()) { if !self.tools.relay_catalog.offers(a, m) { next.agent_relay_model = None; } }
                    // Review F29: Automatic starts with Claude; a model no Claude account offers (a Codex or Grok one) goes too.
                    if account.is_none() && next.agent_relay_model.as_deref().is_some_and(|m| !automatic_runs(&self.tools.relay_catalog, m)) { next.agent_relay_model = None; }
                }
                next.agent_relay_account = account;
                self.apply_menu_settings(next)?;
            }
            // Stay on the replacement after a failure (`emergency_recovery`): account and model in one change, so the relay
            // restarts once and `Emergency::choose` finds what it already runs (no move).
            ui::UiAction::SelectRelayRoute { model, account } => {
                if crate::edition::RELAY_ONLY && model.as_ref().is_some_and(|id|
                    !self.tools.emergency.is_incumbent(&account, id) &&
                    (!self.tools.relay_catalog.offers(&account, id)
                    || !crate::background_call::t3::selectable(&account, agent::now_ms()))) {
                    self.tools.agent_notice("That relay is no longer available.".into());
                    self.publish_settings();
                    self.tools.refresh_relay_catalog();
                    return Ok(());
                }
                let mut next = self.settings.clone();
                next.agent_relay = true;
                next.agent_relay_account = Some(account);
                if model.is_some() { next.agent_relay_model = model; }
                if next.agent_relay == self.settings.agent_relay && next.agent_relay_account == self.settings.agent_relay_account && next.agent_relay_model == self.settings.agent_relay_model { return Ok(()); }
                self.apply_menu_settings(next)?;
            }
            ui::UiAction::SelectApiModel { provider, id } => {
                // Only an added model that can run is selectable; the menu disables the others and says why.
                // A refused pick sends the settings back, so the menu shows what really runs, not the row clicked.
                let refused = |me: &mut Self| { me.publish_settings(); Ok(()) };
                let Some(model) = self.settings.api_models.iter().find(|m| m.key() == (provider.as_str(), id.as_str())) else { return refused(self) };
                if model.unsupported().is_some() { return refused(self); }
                if let Some(p) = model.provider_info() {
                    if !agent::provider::has_credential(p) { return refused(self); }
                }
                let mut next = self.settings.clone();
                next.agent_model = agent::provider::AgentModel::Api { provider, id };
                next.agent_relay = false;
                crate::background_model::follow_agent(&mut next); // Foster item 6: no background model yet takes it
                self.apply_menu_settings(next)?;
            }
            ui::UiAction::SetApiModelAdded { provider, id, on } => {
                let mut next = self.settings.clone();
                if on {
                    if next.api_models.iter().any(|m| m.key() == (provider.as_str(), id.as_str())) { return Ok(()); }
                    let Some(model) = self.tools.api.catalog_model(&provider, &id) else { return Ok(()) };
                    if model.unsupported().is_some() { return Ok(()); }
                    next.api_models.push(model);
                } else {
                    next.api_models.retain(|m| m.key() != (provider.as_str(), id.as_str()));
                }
                self.apply_menu_settings(next)?;
            }
            // Audit 27 Oct, F2: added rows were frozen as captured; the account's list now reaches them. Metadata only:
            // the running Pi keeps its configuration; the figures are saved and handed to the agent's supervisor (as a
            // thinking change is, `Command::Thinking`), so its next start (a model, slider or thinking change, a reload, a
            // crash restart) uses them, and a catalog load never interrupts a turn.
            ui::UiAction::RefreshApiModels { provider } => {
                if provider != agent::provider::CHATGPT { return Ok(()); }
                let refreshed: Vec<agent::provider::ApiModel> = self.settings.api_models.iter().map(|m| {
                    let fresh = (m.provider == provider).then(|| self.tools.api.catalog_model(&m.provider, &m.id)).flatten();
                    fresh.map_or_else(|| m.clone(), |f| m.refreshed(&f))
                }).collect();
                if refreshed == self.settings.api_models { return Ok(()); }
                self.settings.api_models = refreshed;
                self.tools.api.set_settings(&self.settings);
                self.thinking_changed()?;
                self.save_or_note();
            }
            ui::UiAction::SetApiModelContext { provider, id, tokens } => {
                let mut next = self.settings.clone();
                let Some(model) = next.api_models.iter_mut().find(|m| m.key() == (provider.as_str(), id.as_str())) else { return Ok(()) };
                // Only one of the slider's stops; anything else snaps to the nearest.
                model.context_budget = Some(model.snap(tokens));
                self.apply_menu_settings(next)?;
            }
            ui::UiAction::SetApiModelThinking { provider, id, level } => {
                if !agent::provider::THINKING_ORDER.contains(&level.as_str()) { return Ok(()); }
                let mut next = self.settings.clone();
                let Some(model) = next.api_models.iter_mut().find(|m| m.key() == (provider.as_str(), id.as_str())) else { return Ok(()) };
                if model.thinking.as_deref() == Some(level.as_str()) { return Ok(()); }
                model.thinking = Some(level);
                let live = next.agent_model.api() == Some((provider.as_str(), id.as_str()));
                self.apply_menu_settings(next)?;
                if live { self.thinking_changed()?; }
            }
            // [menu lane] The built-in engine's context slider: one of its stops for the current model.
            ui::UiAction::SetEngineContext(tokens) => {
                // Kept per engine model: with none picked there is nothing to keep it for.
                if self.settings.engine_model.is_empty() { return Ok(()); }
                let mut next = self.settings.clone();
                if next.engine_context.get(&next.engine_model) == Some(&tokens) { return Ok(()); }
                next.engine_context.insert(next.engine_model.clone(), tokens);
                self.apply_menu_settings(next)?;
            }
            // Background Tasks ▸ Model: every background job's model from its next pass.
            ui::UiAction::SetBackgroundModel { provider, id } => {
                let Some(model) = crate::background_model::BackgroundModel::from_ui(&provider, &id) else { return Ok(()) };
                // A pick, even of the model already there (the relay-only app's pinned default): chosen, and saved so.
                self.settings.background_chosen = crate::settings::Chosen(true);
                if self.settings.background_model == model && self.settings.background_model_picked { return Ok(()); }
                let mut next = self.settings.clone();
                next.background_model = model;
                next.background_model_picked = true;
                self.apply_menu_settings(next)?;
            }
            // Background Tasks ▸ Model ▸ a model's thinking level: that model's calls run at it from the next one (an
            // empty level: each job's own effort again).
            ui::UiAction::SetBackgroundEffort { provider, id, level } => {
                let Some(pick) = crate::background_model::BackgroundEffort::from_ui(&provider, &id, &level) else { return Ok(()) };
                let efforts = crate::background_model::with_effort(&self.settings.background_efforts, &pick);
                if efforts == self.settings.background_efforts { return Ok(()); }
                let mut next = self.settings.clone();
                next.background_efforts = efforts;
                self.apply_menu_settings(next)?;
            }
            // Agent and Model ▸ a T3 model's thinking level: persisted and wired through the T3 relay (empty: T3's default).
            ui::UiAction::SetAgentRelayEffort { provider, id, level } => {
                let Some(instance) = ui::t3_instance(&provider) else { return Ok(()) };
                let id_ok = id.len() <= 256 && !id.trim().is_empty();
                let level_ok = level.len() <= 64 && level.chars().all(|c| c.is_ascii_graphic());
                if !id_ok || !level_ok || !self.tools.relay_catalog.offers(instance, &id) { return Ok(()); }
                let pick = crate::background_model::BackgroundEffort {
                    provider: format!("{}{instance}", ui::T3_PROVIDER_PREFIX),
                    id,
                    level,
                };
                let efforts = crate::background_model::with_effort(&self.settings.agent_relay_efforts, &pick);
                if efforts == self.settings.agent_relay_efforts { return Ok(()); }
                let mut next = self.settings.clone();
                next.agent_relay_efforts = efforts;
                self.apply_menu_settings(next)?;
            }
            // Background Tasks ▸ a task's own Model: that task's calls run on it from its next pass; an empty provider puts
            // the task back on Background Tasks ▸ Model. A model the menu would not offer is refused.
            ui::UiAction::SetTaskModel { task, provider, id } => {
                if !crate::background_model::reads_own_model(task) { return Ok(()); }
                let model = if provider.is_empty() { None } else {
                    let Some(m) = crate::background_model::BackgroundModel::from_ui(&provider, &id) else { return Ok(()) };
                    // Suggestions runs a tool loop: never on T3, but in Heimdall T3 (`suggester::t3`).
                    if !crate::background_model::task_accepts(task, &m) { return Ok(()); }
                    Some(m)
                };
                let models = crate::background_model::with_task_model(&self.settings.task_models, task, model);
                if models == self.settings.task_models { return Ok(()); }
                let mut next = self.settings.clone();
                next.task_models = models;
                self.apply_menu_settings(next)?;
            }
            // The background fallback's paid step (the Anthropic API key): Toby's money, off by default; the `settings`
            // tool sends it.
            ui::UiAction::SetBackgroundFallbackPaid(on) => {
                if self.settings.background_fallback_paid == on { return Ok(()); }
                let mut next = self.settings.clone();
                next.background_fallback_paid = on;
                self.apply_menu_settings(next)?;
            }
            // Background Tasks ▸ a task's toggle: the job skips its passes while off.
            ui::UiAction::SetBackgroundTask { task, on } => {
                let mut next = self.settings.clone();
                next.background_off.retain(|k| k != task.key());
                if !on { next.background_off.push(task.key().into()); }
                if next.background_off == self.settings.background_off { return Ok(()); }
                self.apply_menu_settings(next)?;
            }
            // ---- night1130 accounts-routing ----
            // Background Tasks ▸ All Background Tasks (bug note 2026-11-30T07-13-55): every recurring job at once.
            ui::UiAction::SetBackgroundAll(on) => {
                if self.settings.background_all_off == !on { return Ok(()); }
                let mut next = self.settings.clone();
                next.background_all_off = !on;
                self.apply_menu_settings(next)?;
            }
            // Agent ▸ Allowed Accounts, or Toby's words through the settings tool (30 Nov 10:05).
            ui::UiAction::SetAllowedAccounts(list) => {
                let mut list: Vec<String> = list.iter().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
                list.dedup();
                if list == self.settings.allowed_accounts { return Ok(()); }
                let mut next = self.settings.clone();
                next.allowed_accounts = list;
                self.apply_menu_settings(next)?;
            }
            // ---- end night1130 accounts-routing ----
            // ---- custom1204 allow ---- Toby's intent, 4 Dec 22:11: pasting a custom endpoint IS the choice to use it;
            // its account joins the list, so the model he then picks runs there instead of moving to Haiku.
            ui::UiAction::AllowAccount { instance, why } => {
                let Some(list) = agent::accounts::with_allowed(&self.settings.allowed_accounts, &instance) else { return Ok(()) };
                let mut next = self.settings.clone();
                next.allowed_accounts = list;
                self.apply_menu_settings(next)?;
                let line = format!("Allowed accounts: {instance} added ({why})");
                crate::diagnostics::line("accounts", &line);
                self.note_line(&line);
            }
            // ---- night1206 fallback ---- the local relay's remembered yes to a cloud model (`local_fallback`).
            ui::UiAction::SetLocalCloudFallback(on) => {
                if self.settings.local_cloud_fallback == on { return Ok(()); }
                let mut next = self.settings.clone();
                next.local_cloud_fallback = on;
                self.apply_menu_settings(next)?;
                let line = if on { "Local model: a cloud model stands in from now on when it does not answer" } else { "Local model: never replaced by a cloud model by itself" };
                crate::diagnostics::line("relay", line);
                self.note_line(line);
            }
            // ---- end ----
            // ---- agent install ---- The paste is the choice to use the endpoint: where no model is chosen (the public
            // edition's blank start, an agent's install with a Custom endpoint only), its tested model runs the agent and
            // the background jobs. A model already chosen stays (a connection is not a pick, 30 Oct).
            ui::UiAction::AdoptCustomModel { instance, model } => {
                let mut next = self.settings.clone();
                let mut took = vec![];
                if next.agent_relay_model.is_none() && next.agent_relay_account.is_none() {
                    next.agent_relay = true;
                    next.agent_relay_model = Some(model.clone());
                    next.agent_relay_account = Some(instance.clone());
                    took.push("the agent");
                }
                // Nothing chosen: empty, or the relay-only app's in-memory pin of an unchosen model (`background_chosen`).
                if next.background_model.is_none() || !next.background_chosen.0 {
                    next.background_model = crate::background_model::BackgroundModel { provider: format!("{}{instance}", ui::T3_PROVIDER_PREFIX), id: model.clone() };
                    next.background_chosen = crate::settings::Chosen(true);
                    took.push("Background Tasks");
                }
                if took.is_empty() { return Ok(()); }
                self.apply_menu_settings(next)?;
                let line = format!("Custom provider: {} {} on {model}", took.join(" and "), if took.len() > 1 { "run" } else { "runs" });
                crate::diagnostics::line("setup", &line);
                self.note_line(&line);
            }
            ui::UiAction::SetEngineThinking(level) => {
                if !agent::provider::LOCAL_THINKING.contains(&level.as_str()) || self.settings.engine_model.is_empty() { return Ok(()); }
                let mut next = self.settings.clone();
                if next.engine_thinking.insert(next.engine_model.clone(), level.clone()).as_deref() == Some(level.as_str()) { return Ok(()); }
                let live = next.agent_model.is_local();
                self.apply_menu_settings(next)?;
                if live { self.thinking_changed()?; }
            }
            // A provider connected: its default model joins the list. The agent keeps a model it has: a connection is not
            // a pick (30 Oct 01:2x; until then it became the agent's model). An agent with nothing chosen (the public
            // edition's blank start: Setup's Codex or OpenCode Go tile, a first key) takes it. A catalog not loaded yet
            // leaves the offer waiting; the hub sends it again when the catalog loads (`Hub::offer_default`).
            ui::UiAction::AddProviderDefault { provider } => {
                let Some(p) = agent::provider::provider(&provider) else { return Ok(()) };
                let hub = self.tools.api.clone();
                if !agent::provider::has_credential(p) { hub.default_taken(p.id); return Ok(()); }
                let adopt = !self.settings.agent_model.is_chosen() && !self.settings.agent_relay;
                let Some(model) = connection_default(&self.settings.api_models, p, hub.default_model(p.id).as_deref(), |id| hub.catalog_model(p.id, id), hub.catalog_rows(p.id)) else { return Ok(()) };
                hub.default_taken(p.id);
                let mut next = self.settings.clone();
                if !next.api_models.iter().any(|m| m.key() == model.key()) { next.api_models.push(model.clone()); }
                if adopt {
                    next.agent_model = agent::provider::AgentModel::Api { provider: model.provider.clone(), id: model.id.clone() };
                    // Foster item 6 (3 Dec): Setup's API choice runs the background jobs too, not "No model".
                    crate::background_model::follow_agent(&mut next);
                }
                if next.api_models == self.settings.api_models && next.agent_model == self.settings.agent_model && next.background_model == self.settings.background_model { return Ok(()); }
                self.apply_menu_settings(next)?;
            }
            ui::UiAction::StartProviderLogin { provider } => {
                self.tools.api.start_login(provider);
                return Ok(());
            }
            ui::UiAction::CancelProviderLogin { provider } => {
                self.tools.api.cancel_login(&provider);
                return Ok(());
            }
            // ---- speech voice (night 1022 menu) ----
            ui::UiAction::ConnectProviderKey { provider, key } if provider == ui::speech_voice::ELEVENLABS => {
                self.tools.speech_voices.connect_elevenlabs(key);
                return Ok(());
            }
            // Personalise ▸ the name, the user's name, the wake words or the mark: applied live and saved.
            ui::UiAction::Identity(action) => {
                let mut next = self.settings.clone();
                match next.identity.apply(&action) {
                    Ok(true) => { self.apply_menu_settings(next)?; self.save_or_note(); }
                    Ok(false) => {}
                    Err(e) => self.note_line(&format!("Personalise: {e}")),
                }
                return Ok(());
            }
            ui::UiAction::SpeechVoice(action) => {
                let mut next = self.settings.clone();
                if next.speech_voice.apply(&action) { self.apply_menu_settings(next)?; }
                // ---- night1208 voice (bug note 2026-12-07T23-06-34) ---- choosing Drama ends a memory hold at once
                // when memory has room for Jarvis now, and otherwise says why Phonon S still speaks (speak/drama3.rs `pick`).
                if matches!(action, ui::speech_voice::SpeechVoiceAction::SetLocal(ui::speech_voice::LocalVoice::Drama3)) && !self.replay {
                    self.tools.drama3.pick();
                }
                // ---- end ----
                match action {
                    ui::speech_voice::SpeechVoiceAction::DisconnectElevenLabs => {
                        if let Err(e) = self.tools.speech_voices.disconnect_elevenlabs() { self.note_line(&format!("Disconnect failed: {e:#}")); }
                    }
                    ui::speech_voice::SpeechVoiceAction::DisconnectOwnEngine => {
                        if let Err(e) = self.tools.speech_voices.disconnect_own() { self.note_line(&format!("Disconnect failed: {e:#}")); }
                    }
                    ui::speech_voice::SpeechVoiceAction::RefreshOwnEngine => {
                        #[cfg(not(test))]
                        if !self.replay { self.tools.speech_voices.refresh_own(); }
                    }
                    ui::speech_voice::SpeechVoiceAction::RefreshElevenLabs | ui::speech_voice::SpeechVoiceAction::SetApi(true) => {
                        #[cfg(not(test))]
                        if !self.replay { self.tools.speech_voices.refresh_elevenlabs(); }
                    }
                    _ => {}
                }
                // "The sample of the voice should be played" when he clicks a voice.
                // Tests never reach the speaker or load a voice.
                #[cfg(not(test))]
                if matches!(action, ui::speech_voice::SpeechVoiceAction::SetLocal(_) | ui::speech_voice::SpeechVoiceAction::SetPreset(_)
                    | ui::speech_voice::SpeechVoiceAction::SetPokkaVoice { .. }
                    | ui::speech_voice::SpeechVoiceAction::SetElevenLabsVoice { .. } | ui::speech_voice::SpeechVoiceAction::SetOwnVoice { .. }
                    | ui::speech_voice::SpeechVoiceAction::SetApi(true)) && !self.replay && !crate::remote_settings::from_phone() {
                    self.tools.preview_voice();
                }
                self.tools.speech_voices.publish();
                return Ok(());
            }
            // ---- end speech voice ----
            ui::UiAction::ConnectProviderKey { provider, key } => {
                self.tools.api.connect_key(provider, key);
                return Ok(());
            }
            // [voices] Speaking ▸ Voice ▸ Own Engine: a local OpenAI-compatible speech server.
            ui::UiAction::ConnectProviderEndpoint { provider, url, key } if provider == ui::speech_voice::OWN_VOICE => {
                self.tools.speech_voices.connect_own(url, key);
                return Ok(());
            }
            // ---- pub1204 custom ---- Heimdall T3's Custom provider: OpenCode in T3 Code takes the endpoint
            // (docs/custom-provider.md); the panel hears how it went from `custom_opencode`.
            ui::UiAction::ConnectProviderEndpoint { provider, url, key } if crate::custom_opencode::routes(&provider) => {
                if !self.replay && !cfg!(test) { crate::custom_opencode::connect_in_background(provider, url, key, self.tools.mcp_actions.menu.lock().unwrap().clone()); }
                return Ok(());
            }
            // [providers] An OpenAI-compatible server or Toby's own local engine.
            ui::UiAction::ConnectProviderEndpoint { provider, url, key } => {
                self.tools.api.connect_endpoint(provider, url, key);
                return Ok(());
            }
            ui::UiAction::DisconnectProvider { provider } if crate::custom_opencode::routes(&provider) => {
                if !self.replay && !cfg!(test) { crate::custom_opencode::disconnect_in_background(); }
            }
            ui::UiAction::DisconnectProvider { provider } => {
                if let Err(e) = self.tools.api.disconnect(&provider) { self.note_line(&format!("Disconnect failed: {e:#}")); }
            }
            ui::UiAction::RefreshApiCatalog => {
                // The menu opened: which engine precisions are on this Mac now; old reasons on their rows go.
                self.engine_menu_opened();
                #[cfg(not(test))]
                if !self.replay { crate::engine_picker::live().refresh_async(self.data.clone(), self.ui); }
                #[cfg(not(test))]
                if !self.replay { if crate::api_providers::starts_providers() { self.tools.api.refresh(false); } self.tools.emergency.refresh_relay_models(); self.tools.refresh_relay_catalog(); } // ---- t3native ---- no catalog fetch in Heimdall T3 (F21)
                // The menu opened: "Bug Notes (N)" counts the inbox as it is now (the night round may have cleared it).
                if self.bugs.refresh() { self.ui(ui::UiUpdate::BugNotes(self.bugs.listed.clone())); }
                return Ok(());
            }
            ui::UiAction::RefreshHarnessModels { provider } => {
                #[cfg(not(test))]
                if !self.replay { self.tools.refresh_harness_models(&provider); }
                let _ = provider;
                return Ok(());
            }
            ui::UiAction::SetDryRun(_) => {
                // The callback already ordered this intent; settings follow the latch.
                use agent::delivery::StopReason;
                self.tools.menu_intent_processed(StopReason::Agent);
                let off = self.tools.agent_enabled.stopped_for(StopReason::Agent);
                if !off && self.settings.dry_run && !self.replay {
                    // Agent pre-flight: on is accepted only once the harness can start (pipeline/resilience.rs).
                    self.start_preflight();
                } else {
                    if off {
                        self.cancel_preflight();
                        let cue = self.health.clear("agent");
                        self.health_cue(cue);
                        self.ui(ui::UiUpdate::Health(ui::HealthCue::Clear { key: "harness".into() }));
                    }
                    let mut next = self.settings.clone(); next.dry_run = off;
                    self.apply_menu_settings(next)?;
                }
            }
            // ---- t3native ---- Agent ▸ Debug Agent in Heimdall T3: T3 Code forward, where the relay's thread is the one
            // titled as `t3::observer::RELAY_TITLES` names it (T3 Code opens no thread from outside: its URL scheme
            // only carries sign-ins).
            ui::UiAction::OpenRelayThread => {
                let home = heimdall_home::Env::current().user_home;
                let detection = t3::install::detect(&home, &t3::install::app_dirs(&home));
                let mut open = std::process::Command::new("/usr/bin/open");
                match detection.best() { Some(app) => { open.arg(&app.path); } None => { open.args(["-b", t3::install::BUNDLE_ID]); } }
                if let Err(e) = open.spawn() { self.note_line(&format!("Debug Agent: T3 Code did not open: {e}")); }
                self.ui(ui::UiUpdate::Health(ui::HealthCue::Notice { part: ui::Part::Agent,
                    label: format!("Heimdall's agent is the T3 thread \u{201c}{}\u{201d}", t3::observer::relay_titles()[1]) }));
            }
            ui::UiAction::Health { control: ui::HealthControl::ShowArchive, .. } => {
                std::process::Command::new("/usr/bin/open").arg(self.data.join("archive")).spawn()?;
            }
            // speech-policy (night 3): Speaking ▸ Wake Sound.
            ui::UiAction::SetWakeSound(b) => {
                let mut next = self.settings.clone(); next.wake_sound = b; self.apply_menu_settings(next)?;
            }
            // Toby's live labels for the decider (hotkeys.rs): not settings, so nothing to save.
            ui::UiAction::ForceWake => return self.force_wake(),
            ui::UiAction::ForceSuggest => return self.force_suggest(),
            ui::UiAction::StopSpeaking => return self.stop_press(),
            ui::UiAction::SetIslandsShown(shown) => {
                let mut next = self.settings.clone(); next.islands_hidden = !shown; self.apply_menu_settings(next)?;
            }
            // Islands Display (night 1107, bug note 2026-11-07T02-02-35): follow the pointer or stay on one display.
            ui::UiAction::SetIslandsDisplay(display) => {
                let mut next = self.settings.clone(); next.islands_display = display; self.apply_menu_settings(next)?;
            }
            // Camera and gaze (personal edition, night 1120): kept here; the live loop starts or stops the camera.
            ui::UiAction::SetCamera(b) => {
                let mut next = self.settings.clone(); next.camera = b; self.apply_menu_settings(next)?;
            }
            // Camera ▸ a camera picked (bug note 2026-11-20T13-35-29; `None` the built-in one) and Show Gaze (13-34-01):
            // kept here; the live loop restarts the camera on the new device and sends the marker's points.
            ui::UiAction::SelectCamera(id) => {
                let mut next = self.settings.clone(); next.camera_device = id; self.apply_menu_settings(next)?;
            }
            // Ignore stale events from pre-retirement menus without changing saved preferences.
            ui::UiAction::SetHandBar(_) | ui::UiAction::SetHandBarActions(_) => {}
            ui::UiAction::SetShowGaze(b) => {
                let mut next = self.settings.clone(); next.show_gaze = b; self.apply_menu_settings(next)?;
            }
            // Camera ▸ Eye Tracking (Toby, 22 Nov 19:41): kept; the live loop's camera tick starts or stops gaze on the
            // running camera at once.
            ui::UiAction::SetEyeTracking(b) => {
                let mut next = self.settings.clone(); next.eye_tracking = b; self.apply_menu_settings(next)?;
            }
            // Show Islands on Streams: the UI has already applied it to its windows; this keeps it.
            ui::UiAction::SetIslandsOnStreams(b) => {
                let mut next = self.settings.clone(); next.islands_on_streams = b; self.apply_menu_settings(next)?;
            }
            ui::UiAction::SetComputerControl(b) => {
                let mut next = self.settings.clone(); next.computer_control = b;
                // Review 19 Nov (S2): an off is Toby's unless the agent's settings tool sent it; any on clears the mark.
                let by_agent = crate::settings_tool::take_agent_control();
                next.computer_control_off_by_user = !b && !by_agent;
                self.apply_menu_settings(next)?;
            }
            ui::UiAction::SetSpeakReplies(b) => {
                let mut next = self.settings.clone(); next.speak_replies = b; self.apply_menu_settings(next)?;
            }
            ui::UiAction::SetVoiceSpeed(percent) => {
                let mut next = self.settings.clone();
                next.voice_speed_percent = percent.clamp(speak::stretch::MIN_PERCENT, speak::stretch::MAX_PERCENT);
                self.apply_menu_settings(next)?;
                // "whenever I change the slider, the sample sound should be … shown like how fast
                // do you actually speak".
                // Not for a speed chosen on the phone (remote_settings.rs `from_phone`).
                if !self.replay && !crate::remote_settings::from_phone() {
                    if let Err(e) = self.tools.play_voice_sample() {
                        crate::diagnostics::record(&self.evidence, "voice_sample", "heimdall:voice", serde_json::json!({"error":format!("{e:#}")}));
                    }
                }
            }
            // The ack's delay, the island's with it (the `settings` tool's `ack_delay`).
            ui::UiAction::SetAckDelay(ms) => {
                let mut next = self.settings.clone(); next.ack_delay_ms = ms.min(crate::settings::MAX_ACK_DELAY_MS); self.apply_menu_settings(next)?;
            }
            // Standard or Fast (the `settings` tool's `agent_speed`); Pi reads it per request.
            ui::UiAction::SetAgentSpeed(speed) => {
                let mut next = self.settings.clone(); next.agent_speed = speed; self.apply_menu_settings(next)?;
            }
            // [chrome] n1022 stage 3: a double-click on a voice's label in the transcript, named.
            ui::UiAction::NameTranscriptSpeaker { line_id, source, speaker, name } => {
                self.name_transcript_speaker(line_id, &source, &speaker, &name)?;
            }
            // The name entry window's typed name (`UiUpdate::VoiceNameEntry`; the island's voice cards now type it inline).
            ui::UiAction::NameVoice { code, name } => {
                self.rename_voice(&code, &name)?;
            }
            ui::UiAction::UnignoreSpeaker { id } => {
                let shared = self.enrollment_lock.clone();
                let _guard = shared.lock().unwrap();
                let path = self.data.join("speakers.json");
                let mut store = self.load_store()?;
                // A forgotten coded voice (by its code) or a voice ignored on the old prompt.
                if store.set_irrelevant(&id, false) || store.unignore(&id) {
                    store.save(&path)?;
                    for d in self.discord.values() {
                        d.actor.send(crate::speakers_runtime::Work::Store(store.clone()))?;
                    }
                }
                drop(_guard);
                self.send_speakers();
            }
            // ---- end Don't ask again
            ui::UiAction::ForgetSpeaker { id } => {
                let shared = self.enrollment_lock.clone();
                let _guard = shared.lock().unwrap();
                let path = self.data.join("speakers.json");
                let mut store = self.load_store()?;
                store.names.remove(&id);
                store.save(&path)?;
                self.rename_recovered(&id,"Unknown")?;
                for d in self.discord.values() {
                    d.actor
                        .send(crate::speakers_runtime::Work::Store(store.clone()))?;
                    d.actor
                        .send(crate::speakers_runtime::Work::Forget(id.clone()))?;
                }
                drop(_guard);
                // The listened guests follow the file (listen_to.rs).
                self.send_speakers();
            }
            ui::UiAction::RenameSpeaker { id, name } => {
                self.rename_voice(&id, &name)?;
            }
            ui::UiAction::ListenToSpeaker { id, on } => {
                // A refused switch (the voice renamed or forgotten meanwhile) goes back to what the file says.
                if let Err(e) = self.set_listening(&id, on, "menu") {
                    self.send_speakers();
                    return Err(e);
                }
            }
            // A voice card's name field: each keystroke is a pick the island keeps until Return; nothing to do here.
            ui::UiAction::AgentNotice(ui::agent_notice::AgentNoticeAction::Pick { request_id, .. })
                if request_id.starts_with(crate::voice_namer::CARD_PREFIX) || request_id.starts_with(crate::voice_suggest::CARD_PREFIX) => {}
            // Esc in its name field put the voice card away: the namer's next card may come.
            ui::UiAction::AgentNotice(ui::agent_notice::AgentNoticeAction::Dismiss { request_id })
                if request_id.starts_with(crate::voice_namer::CARD_PREFIX) || request_id.starts_with(crate::voice_suggest::CARD_PREFIX) =>
            {
                self.voice_card_dismissed(&request_id);
            }
            ui::UiAction::AgentNotice(ui::agent_notice::AgentNoticeAction::Answer { request_id, answers, .. })
                if request_id.starts_with(crate::voice_namer::CARD_PREFIX) || request_id.starts_with(crate::voice_suggest::CARD_PREFIX) =>
            {
                // The voice card has one question: its label is the choice, or the name typed in its field.
                let choice = answers.first().and_then(|a| a.labels.first()).cloned().unwrap_or_default();
                let typed = answers.first().and_then(|a| a.other.clone());
                self.voice_card_answer(&request_id, &choice, typed.as_deref())?;
            }
            // ---- t3native ---- A persona's account card (persona/choice.rs).
            #[cfg(feature = "t3native")]
            ui::UiAction::AgentNotice(ui::agent_notice::AgentNoticeAction::Answer { request_id, answers, .. })
                if request_id.starts_with(crate::persona::choice::PREFIX) =>
            {
                let choice = answers.first().and_then(|a| a.labels.first()).cloned().unwrap_or_default();
                if let Some(c) = crate::persona::choice::chooser() { c.answer(&request_id, &choice); }
            }
            #[cfg(feature = "t3native")]
            ui::UiAction::AgentNotice(ui::agent_notice::AgentNoticeAction::Dismiss { request_id })
                if request_id.starts_with(crate::persona::choice::PREFIX) =>
            {
                if let Some(c) = crate::persona::choice::chooser() { c.answer(&request_id, ""); }
            }
            // The recovery card and the return question (`emergency_recovery`): the controller acts on the answer; a
            // local-model pick is switched to here, by the menu's own path.
            ui::UiAction::AgentNotice(ui::agent_notice::AgentNoticeAction::Answer { request_id, answers, .. })
                if request_id.starts_with(crate::emergency_recovery::PREFIX) || request_id.starts_with(crate::emergency_recovery::RETURN_PREFIX) =>
            {
                let choice = answers.first().and_then(|a| a.labels.first()).cloned().unwrap_or_default();
                if let Some(model) = self.tools.emergency.answer(&request_id, &choice) {
                    // Pi failed: the hand-back returns to its model. The relay itself was the agent: the idle API model
                    // is not what ran, so nothing offers it later.
                    if self.settings.agent_relay { self.tools.emergency.no_fallback(); }
                    else { self.tools.emergency.local_fallback(self.settings.selected_api_model().cloned()); }
                    self.action(ui::UiAction::SelectEngineModel(model))?;
                }
            }
            ui::UiAction::AgentNotice(ui::agent_notice::AgentNoticeAction::Dismiss { request_id })
                if request_id.starts_with(crate::emergency_recovery::PREFIX) || request_id.starts_with(crate::emergency_recovery::RETURN_PREFIX) =>
            {
                self.tools.emergency.answer(&request_id, "");
            }
            // ---- fix1203 review (opus #5) ---- the Mac's DNS cache is stuck: his tap clears it (macOS asks for his
            // password or Touch ID); "Not now" or closing it only puts it away.
            ui::UiAction::AgentNotice(ui::agent_notice::AgentNoticeAction::Answer { request_id, answers, .. })
                if request_id.starts_with(crate::dns_clear::CARD_PREFIX) =>
            {
                self.ui(ui::UiUpdate::DismissAgentNotice(request_id.clone()));
                let choice = answers.first().and_then(|a| a.labels.first()).cloned().unwrap_or_default();
                if crate::dns_clear::wants_clear(&choice) { eprintln!("network: the user asked to clear the Mac's DNS cache"); crate::dns_clear::clear(); }
            }
            ui::UiAction::AgentNotice(ui::agent_notice::AgentNoticeAction::Dismiss { request_id })
                if request_id.starts_with(crate::dns_clear::CARD_PREFIX) =>
            {
                self.ui(ui::UiUpdate::DismissAgentNotice(request_id.clone()));
            }
            // Nothing can cover (`emergency_local`): Yes switches to the local model, No waits for the quota.
            ui::UiAction::AgentNotice(ui::agent_notice::AgentNoticeAction::Answer { request_id, answers, .. })
                if request_id.starts_with(crate::emergency_local::CARD_PREFIX) =>
            {
                let choice = answers.first().and_then(|a| a.labels.first()).cloned().unwrap_or_default();
                self.emergency_local_answer(&request_id, &choice)?;
            }
            ui::UiAction::AgentNotice(ui::agent_notice::AgentNoticeAction::Dismiss { request_id })
                if request_id.starts_with(crate::emergency_local::CARD_PREFIX) =>
            {
                self.emergency_local_answer(&request_id, crate::emergency_local::NO)?;
            }
            // The main model answers again after the local stand-in: Yes picks it, as Toby's own pick in the menu would.
            ui::UiAction::AgentNotice(ui::agent_notice::AgentNoticeAction::Answer { request_id, answers, .. })
                if request_id.starts_with(crate::emergency_local::BACK_PREFIX) =>
            {
                self.ui(ui::UiUpdate::DismissAgentNotice(request_id.clone()));
                let choice = answers.first().and_then(|a| a.labels.first()).cloned().unwrap_or_default();
                if crate::emergency_local::open_back(&request_id) {
                    match crate::emergency_local::take_back(&request_id, &choice) {
                        Some(back) => {
                            eprintln!("emergency: user chose to go back to {}", back.id);
                            return self.action(ui::UiAction::SelectApiModel { provider: back.provider, id: back.id });
                        }
                        None => { eprintln!("emergency: user stays on the local model"); self.tools.emergency.keep_local(); }
                    }
                }
                return Ok(());
            }
            // Closing the card is a No.
            ui::UiAction::AgentNotice(ui::agent_notice::AgentNoticeAction::Dismiss { request_id })
                if request_id.starts_with(crate::emergency_local::BACK_PREFIX) =>
            {
                if crate::emergency_local::open_back(&request_id) {
                    let _ = crate::emergency_local::take_back(&request_id, crate::emergency_local::NO);
                    self.tools.emergency.keep_local();
                }
                return Ok(());
            }
            ui::UiAction::AgentNotice(action) => {
                if let Some(runtime) = &self.agent { runtime.notice_action(action)?; }
            }
            ui::UiAction::AgentWindow(action) => {
                let runtime=self.agent.as_ref().context("Agent is not running")?;
                runtime.window_action(action)?;
            }
            ui::UiAction::ShowArchive => {
                std::process::Command::new("/usr/bin/open")
                    .arg(self.data.join("archive"))
                    .spawn()?;
            }
            ui::UiAction::SetLaunchAtLogin(b) => {
                let mut next = self.settings.clone(); next.launch_at_login = b; self.apply_menu_settings(next)?;
            }
            // Engine packages v1: manifest refresh, off-main switching, folder reveal, and local author docs.
            // The rescan hashes package files: off the pipeline thread, the new rows pushed when it lands.
            ui::UiAction::ChooseStockSpeaker { option, pin, speaker } => {
                if self.replay { return Ok(()); }
                let result = heimdall_engines::choose_stock_speaker(&option, &pin, &speaker);
                let mut state = crate::engine_picker::live().ui_state(&self.data);
                if result.is_err() {
                    if let Some(row) = state.capabilities.iter_mut().find(|r| r.capability == "speech") {
                        row.error = Some("Could not save this speaker. Refresh the pack.".into());
                    }
                }
                self.ui(ui::UiUpdate::EnginePackages(state));
                return Ok(());
            }
            ui::UiAction::RefreshEngines => {
                if self.replay { return Ok(()); }
                crate::engine_picker::live().refresh_async(self.data.clone(), self.ui);
                return Ok(());
            }
            ui::UiAction::SelectEngine { capability, option, local, approve_custom, pin } => {
                if self.replay { return Ok(()); }
                if let Some(cap) = heimdall_engines::Capability::from_key(&capability) {
                    crate::engine_picker::live().select_async(cap, option, local, approve_custom, pin, self.data.clone(), self.ui);
                } else {
                    self.ui(ui::UiUpdate::EnginePackages(crate::engine_picker::live().ui_state(&self.data)));
                }
                return Ok(());
            }
            // The host settled a selection (Mac, phone, put-back or start): the decider follows it now, no restart.
            ui::UiAction::EngineSettled { capability } => {
                if capability == heimdall_engines::Capability::Decider.key() {
                    self.decider_engine_changed();
                }
                return Ok(());
            }
            ui::UiAction::OpenEnginesFolder => {
                let dir = crate::engine_picker::ensure_engines_dir(&self.data)?;
                #[cfg(not(test))]
                std::process::Command::new("/usr/bin/open").arg(dir).spawn()?;
                #[cfg(test)]
                let _ = dir;
                return Ok(());
            }
            ui::UiAction::OpenEngineDoc(capability) => {
                match crate::engine_picker::resolve_or_materialize_doc(&self.data, capability.as_deref()) {
                    Ok(path) => {
                        #[cfg(not(test))]
                        std::process::Command::new("/usr/bin/open").arg(path).spawn()?;
                        #[cfg(test)]
                        let _ = path;
                    }
                    Err(e) => self.note_line(&format!("Engine docs unavailable: {e:#}")),
                }
                return Ok(());
            }
            _ => {}
        }
        self.runtime_settings_ui();
        self.save_or_note();
        Ok(())
    }
}

// ---- drop reservations (drop_reserve.rs): a drop's place held from its moment while its contents are made ready ----
impl Pipeline {
    /// Files promised at `at_ms` (main.rs promised them in `drop_reserve::promises`): their place is held now; they are
    /// described when they land, by `PROMISE_LIMIT` (less `MARGIN`). Nothing promised there (released, or
    /// forgotten): nothing to hold, and files that land take the ordinary path.
    fn reserve_promised(&mut self, at_ms: u64) -> Result<()> {
        use crate::drop_reserve as r;
        let Some(files) = r::promises().attach(at_ms) else { return Ok(()) };
        let by = std::time::Instant::now() + r::PROMISE_LIMIT - r::MARGIN;
        let work = move || r::await_promised(files, at_ms, by, r::promises(), crate::drops::describe);
        self.hold_reserved(at_ms, r::not_arrived(), r::PROMISE_LIMIT, serde_json::json!({"label": "files", "kind": "file", "items": 0, "reserved": "promised"}), work)
    }

    /// Holds a drop's place in `DropHold` at its island moment until `limit` from now, with `quick` (never an
    /// unscreened image or an invite) should its message not come, and runs `work` on its own thread to write it. Once
    /// written the live loop looks at once (`drop_tick`): a final waiting on it goes. A failure is said on the island.
    fn hold_reserved(&mut self, at_ms: u64, quick: crate::drops::Message, limit: std::time::Duration, facts: serde_json::Value, work: impl FnOnce() -> crate::drop_reserve::Outcome + Send + 'static) -> Result<()> {
        use crate::drop_reserve::Outcome;
        let now = std::time::Instant::now();
        let wall_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_millis() as u64);
        let at = super::drops::drop_instant(at_ms, wall_ms, now);
        let speaking = self.drops.is_open(at);
        let (tx, rx) = std::sync::mpsc::channel();
        let (back, ui) = (self.internal.0.clone(), self.ui);
        let spawned = std::thread::Builder::new().name("notch-drop-reserve".into()).spawn(move || {
            let outcome = work();
            let failed = match &outcome { Outcome::Failed { notice, .. } => Some(*notice), Outcome::Ready(_) => None };
            if let Some(text) = failed { crate::drop_reserve::notice(ui, text); }
            let m = outcome.message();
            let ready = serde_json::json!({"lines": m.lines.len(), "images": m.images.len(), "failed": failed});
            let _ = tx.send(match outcome { Outcome::Ready(m) | Outcome::Failed { message: m, .. } => m });
            let _ = back.send(super::resilience::Internal::Inference(Box::new(move |p: &mut Pipeline| {
                p.index.evidence.event("notch_drop_ready", "notch", &[], capture::host_now_ns(), ready)?;
                p.drop_tick()
            })));
        });
        if let Err(e) = spawned {
            // Its sender went with the closure: the hold takes `quick` (screened) at its next look, which comes at once,
            // and the island says so.
            eprintln!("drop: its reader did not start: {e}");
            crate::drop_reserve::notice(self.ui, crate::drop_reserve::NOT_ARRIVED);
            let _ = self.internal.0.send(super::resilience::Internal::Inference(Box::new(|p: &mut Pipeline| p.drop_tick())));
        }
        self.drops.dropped_reserved(rx, quick, at, now + limit);
        let mut facts = facts;
        facts["toby_speaking"] = speaking.into();
        facts["handed_ms"] = (now.saturating_duration_since(at).as_millis() as u64).into();
        facts["limit_ms"] = (limit.as_millis() as u64).into();
        self.index.evidence.event("notch_drop", "notch", &[], capture::host_now_ns(), facts)?;
        Ok(())
    }
}

/// Island cards the app itself shows and answers in `Pipeline::action` (suggestions, relay recovery and return, the
/// local-model cards, voice names). main.rs's `ui_action_callback` sends their answers, picks and dismissals to the
/// live loop; every other card id is an agent question (bug note 2026-11-05T02-53-27: they all went to the agent's
/// question path and failed with ASK_NOT_FOUND). Friends' cards are answered in main.rs itself.
pub(crate) fn app_owns_card(request_id: &str) -> bool {
    [
        crate::emergency_recovery::PREFIX,
        crate::emergency_recovery::RETURN_PREFIX,
        crate::emergency_local::CARD_PREFIX,
        crate::emergency_local::BACK_PREFIX,
        crate::dns_clear::CARD_PREFIX,
        crate::voice_namer::CARD_PREFIX,
        crate::voice_suggest::CARD_PREFIX,
        #[cfg(feature = "t3native")]
        crate::persona::choice::PREFIX,
    ]
    .iter()
    .any(|p| request_id.starts_with(p))
}

impl Pipeline {
    /// The `emergency_local` card's answer. Yes: the main model is remembered for the hand-back
    /// (`Emergency::local_fallback`), then the engine's model is picked as the menu picks it (the engine starts, and
    /// downloads the model first when it is missing). No (or the card dismissed): the quiet waiting line.
    pub(super) fn emergency_local_answer(&mut self, request_id: &str, choice: &str) -> Result<()> {
        self.ui(ui::UiUpdate::DismissAgentNotice(request_id.into()));
        let Some(answer) = crate::emergency_local::take_answer(request_id, choice) else { return Ok(()) };
        match answer {
            crate::emergency_local::Answer::Switch(offer) => {
                eprintln!("emergency: the user chose the local model ({}) while no relay covers", offer.model);
                self.tools.emergency.local_fallback(self.settings.selected_api_model().cloned());
                self.action(ui::UiAction::SelectEngineModel(offer.model))
            }
            crate::emergency_local::Answer::Wait(reset) => {
                self.ui(ui::UiUpdate::AgentNotice(crate::emergency_local::waiting(reset)));
                Ok(())
            }
        }
    }
}

/// The model a connection offers (`UiAction::AddProviderDefault`): the provider's default (ChatGPT's probed model, else
/// `connect_default`) as already added, as the catalog describes it, or Anthropic's offline row; when the loaded
/// catalog lacks it, the catalog's first model that can run. `None`: the catalog has not loaded yet.
pub(crate) fn connection_default(
    added: &[agent::provider::ApiModel],
    p: &agent::provider::ProviderInfo,
    default: Option<&str>,
    catalog_model: impl Fn(&str) -> Option<agent::provider::ApiModel>,
    catalog: Option<Vec<agent::provider::ApiModel>>,
) -> Option<agent::provider::ApiModel> {
    if let Some(id) = default {
        if let Some(m) = added.iter().find(|m| m.key() == (p.id, id)) { return Some(m.clone()); }
        if let Some(m) = catalog_model(id).or_else(|| agent::provider::ApiModel::anthropic(id).filter(|_| p.id == agent::provider::ANTHROPIC)) { return Some(m); }
    }
    catalog?.into_iter().find(|m| m.unsupported().is_none())
}

// ---- t3native ----
/// Whether Agent and Model's Automatic can run `model` (Heimdall T3, review F29): Automatic starts with Claude, so a
/// Claude account must offer it; true while T3's catalog is not known.
pub(crate) fn automatic_runs(catalog: &crate::relay_catalog::RelayCatalog, model: &str) -> bool {
    let (_, accounts) = catalog.lists();
    accounts.is_empty() || accounts.iter().any(|a| a.id.to_ascii_lowercase().starts_with("claude") && catalog.offers(&a.id, model))
}
