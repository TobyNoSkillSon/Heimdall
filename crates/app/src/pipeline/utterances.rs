//! Listen events into utterances: admission before commands, finals handed to the agent, waiting calls.
use super::*;

/// The caption a late screenshot carries into the running turn: its words and the clock time they were said (E9.1).
pub(super) fn late_screenshot_caption(words: &str, said_ms: u64) -> String {
    format!("Screenshot for \"{words}\" ({})", agent::clock::local_hms(said_ms))
}

// Ordinary speech at the lower floor still gets both playback checks.
fn playback_voice(voice: Option<heimdall_voice::MicVoice>, user_score: Option<f32>) -> Option<heimdall_voice::MicVoice> {
    use heimdall_voice::MicVoice;
    match voice {
        Some(MicVoice::Owner) if user_score.is_some_and(|s| s < heimdall_voice::MIC_PLAYBACK_MIN) => Some(MicVoice::Unverified),
        other => other,
    }
}

fn command_voice_allowed(identified: bool, voice: Option<heimdall_voice::MicVoice>, user_score: Option<f32>, playback: bool) -> bool {
    use heimdall_voice::MicVoice;
    !playback && match voice {
        Some(MicVoice::Owner) => user_score.is_none_or(|score| score >= heimdall_voice::MIC_PLAYBACK_MIN),
        Some(MicVoice::Heimdall | MicVoice::Unknown) => false,
        Some(MicVoice::Unverified) | None => !identified,
    }
}

#[test]
fn dec14_self_voice_scores_never_authorize_enrolled_screen_commands() {
    // The 19:44:34 score now passes ordinary speech, but must never authorize a screen command.
    use heimdall_voice::{mic_verdict, MicVoice, Scores};
    for (user, own, expected) in [
        (0.21232617, 0.7698841, MicVoice::Heimdall),
        (0.17369619, 0.68243325, MicVoice::Heimdall),
        (0.17222202, 0.6767812, MicVoice::Heimdall),
        (0.5460852, 0.38935217, MicVoice::Owner),
        (0.20450561, 0.818134, MicVoice::Heimdall),
    ] {
        let scores = Scores { user: Some(user), heimdall: Some(("self".into(), own)), room: None };
        for reliable in [true, false] {
            let voice = mic_verdict(&scores, reliable, false);
            assert_eq!(voice, expected);
            assert_ne!(playback_voice(Some(voice), scores.user), Some(MicVoice::Owner));
            assert!(!command_voice_allowed(true, Some(voice), scores.user, false));
        }
    }
}

impl Pipeline {
    pub(super) fn listen(&mut self, e: ListenEvent) -> Result<()> {
        // Speculative word hints emitted during silence (~64 ms) carry zero UI, archive, drop, or
        // command side effects: use them strictly to pre-align and run speaker verification in
        // parallel with SmartTurn endpointing.
        if let ListenEvent::SpeculativeWords {
            source,
            start_ns,
            words,
        } = e
        {
            let obsolete = !self.sources.contains_key(&source)
                || self.source_cutoffs.get(&source).is_some_and(|cutoff| start_ns < *cutoff);
            if !obsolete {
                self.mic_voice_prefetch_words(&source, start_ns, &words);
            }
            return Ok(());
        }
        let (source, ns) = match &e {
            ListenEvent::SpeechStart {
                source,
                host_time_ns,
            }
            | ListenEvent::SpeechEnd {
                source,
                host_time_ns,
            }
            | ListenEvent::Discontinuity {
                source,
                host_time_ns,
            } => (source, *host_time_ns),
            ListenEvent::PartialTranscript { source, words, .. } => {
                (source, words.first().map_or(0, |w| w.start_ns))
            }
            ListenEvent::TranscriptSegment {
                source, start_ns, ..
            }
            | ListenEvent::FinalUtterance {
                source, start_ns, ..
            } => (source, *start_ns),
            ListenEvent::SpeculativeWords { .. } => unreachable!(),
        };
        let event_end = match &e {
            ListenEvent::FinalUtterance { end_ns, .. } | ListenEvent::TranscriptSegment { end_ns, .. } => *end_ns,
            ListenEvent::PartialTranscript { words, .. } => words.last().map_or(ns, |w| w.end_ns),
            _ => ns,
        };
        let obsolete = !self.sources.contains_key(source) || self.source_cutoffs.get(source).is_some_and(|cutoff| {
            if matches!(&e, ListenEvent::FinalUtterance { .. }) { event_end <= *cutoff } else { ns < *cutoff }
        });
        if obsolete {
            self.index.evidence.event("obsolete_worker_event", source, &[], ns,
                serde_json::json!({"event":e,"cutoff_ns":self.source_cutoffs.get(source),"reason":if self.sources.contains_key(source){"before_gap_boundary"}else{"source_closed"}}))?;
            return Ok(());
        }
        // A drop onto the notch waits while his utterance is open (`drops.rs`).
        self.drop_listen(&e);
        {
            self.index.evidence.note(
                "listen_event",
                source,
                &self
                    .active
                    .get(source)
                    .map(|u| {
                        vec![format!(
                            "{}:{}",
                            self.session.file_name().unwrap().to_string_lossy(),
                            u.id
                        )]
                    })
                    .unwrap_or_default(),
                ns,
                serde_json::to_value(&e)?,
            )?;
        }
        // Reserve before early admission can clear the Smart Turn wait.
        let mic_decision = (matches!(&e, ListenEvent::FinalUtterance { .. }) && self.user_source(source))
            .then(|| self.tools.speech_policy.mic_decision());
        let _explicit_hold=if matches!(e,ListenEvent::FinalUtterance {..}) {Some(self.inference()?.hold())}else{None};
        // Latency map (lab/latency): the conductor received this final.
        if let ListenEvent::FinalUtterance { source, end_ns, forced, .. } = &e { if !self.replay { crate::latency::received(source, *end_ns, *forced); } }
        self.admit_before_command(&e)?;
        if self.command_inflight.get(source).copied().unwrap_or(0)>0 && !matches!(e,ListenEvent::Discontinuity {..}) {
            let source=source.to_owned();
            self.command_deferred.entry(source).or_default().push_back(e);
            return Ok(());
        }
        let retry_event=e.clone();
        match e {
            ListenEvent::SpeechStart {
                source,
                host_time_ns,
            } => {
                if self.live_worker.is_none() { if let Some(night) = &self.night { night.activity().speech(&source, true); } }
                self.quiet_since.remove(&source);
                if self.is_call(&source) {
                    // Another participant is talking: the call is live while this voice lasts (bridge/speech_policy.rs).
                    self.tools.speech_policy.other_voice(&source, Some(host_time_ns));
                    self.start_discord(&source, host_time_ns)?;
                    self.judge_call_voice(&source);
                }
                if self.user_source(&source) {
                    self.mic_voice_warm(&source);
                    // Talking over an acknowledgement stops it (pipeline/ack.rs); read before his voice is noted. Not
                    // while he dictates to Vella (pipeline/vella.rs).
                    if !self.vella_dictating(&source) { self.ack_speech_start(&source); }
                    self.island_hold_voice(&source, true, host_time_ns);
                    // Whether this onset waits for the speaker check before it can skip a reply (bridge/hold.rs; bug
                    // note 2026-11-07T04-31-47): his primary microphone, with a check able to run.
                    self.tools.toby.verify(&source, self.primary_mic(&source) && self.voice_check_ready());
                    self.tools.voice(&source, true);
                }
                self.barge_speech_start(&source, host_time_ns)?;
                if !self.active.contains_key(&source) {
                    // A new utterance: whatever the last one's capture still asked of the encoder is given up (mic_voice.rs).
                    self.mic_voice_roll_end(&source);
                    let id = self.early_ids.remove(&(source.clone(),host_time_ns)).unwrap_or_else(||{let id=self.next_id;self.next_id+=1;id});
                    self.active.insert(
                        source,
                        Utterance {
                            id,
                            start: host_time_ns,
                            ..Default::default()
                        },
                    );
                }
            }
            ListenEvent::SpeechEnd {
                source,
                host_time_ns,
            } => {
                if self.live_worker.is_none() { if let Some(night) = &self.night { night.activity().speech(&source, false); } }
                self.tools.voice(&source, false);
                self.tools.speech_policy.other_voice(&source, None);
                if let Some(d) = self.discord.get_mut(&source) {
                    d.speaking = false;
                }
                self.barge_speech_end(&source, host_time_ns)?;
                // Whose voice this was is asked now, so the final rarely waits for it (mic_voice.rs).
                self.mic_voice_prefetch(&source, host_time_ns);
                self.island_hold_voice(&source, false, host_time_ns);
                self.quiet_since.insert(source, host_time_ns);
            }
            ListenEvent::Discontinuity {
                source,
                host_time_ns,
            } => self.gap(&source, host_time_ns, "listen clock discontinuity"),
            ListenEvent::TranscriptSegment {
                source,
                words,
                start_ns,
                end_ns,
                ..
            } => {
                self.ensure_utterance(&source, start_ns);
                self.segments += 1;
                self.index.note("transcript_segment",&source,start_ns,&serde_json::json!({"utterance_id":self.active[&source].id,"end_ns":end_ns,"words":words}))?;
                let u = self.active.get_mut(&source).unwrap();
                u.prefix.extend_from_slice(&words);
                let discard = u.prefix.len().saturating_sub(4096);
                u.prefix.drain(..discard);
                // Its committed words' pieces are checked while the microphone still holds them (mic_voice.rs rolling).
                if self.voice_judged(&source) { self.mic_voice_roll(&source); }
                let all = self.active[&source].prefix.clone();
                self.observe_owned(&source,&words)?;
                self.commands(&source, &all, false)?;
                self.window_commands(&source, &all, end_ns)?;
                self.line(&source, &all, false, None);
            }
            ListenEvent::PartialTranscript { source, words, .. } => {
                self.ensure_utterance(&source, words.first().map_or(0, |w| w.start_ns));
                let mut all = self.active[&source].prefix.clone();
                all.extend(words);
                self.commands(&source, &all, false)?;
                self.line(&source, &all, false, None);
                #[cfg(feature = "t3native")]
                self.hand_talking(&source, &all); // hands (re-review R1)
            }
            ListenEvent::SpeculativeWords { .. } => unreachable!(),
            ListenEvent::FinalUtterance {
                source,
                words,
                start_ns,
                end_ns,
                forced,
                end_of_turn_probability,
                ..
            } => {
                let _inference_hold=self.inference()?.hold();
                self.ensure_utterance(&source, start_ns);
                let mut all = self.active[&source].prefix.clone();
                all.extend_from_slice(&words);
                // Dictated to Vella (at least half of it): archived and given as context, never a wake. His words outside
                // dictation that name Heimdall, say "send it" or follow up still wake as always (pipeline/vella.rs).
                let dictated = self.vella_dictated(&source, &all, start_ns, end_ns) && !self.vella_undictated_wakes(&source, &all, end_ns);
                // An app's words, kept to recognise them on his microphone (pipeline/playback.rs).
                self.note_app_speech(&source, &all);
                // A window roll may leave another speaker in the committed prefix.
                let (track, neutral_named) = if self.sources.get(&source).is_some_and(speech_split::discord_audio) {
                    match self.discord_handoff(&source, &all, None)? {
                        speech_split::Handoff::Owned(track) => (Some(track), None),
                        speech_split::Handoff::Neutral { named } => (None, Some(named)),
                        speech_split::Handoff::Pending => (None, None),
                    }
                } else {
                    (self.track_for(&source, start_ns, end_ns)?, None)
                };
                let neutral = neutral_named.is_some();
                // speech-policy (night 3): an utterance on Toby's microphone lying wholly inside the wake sound's
                // window is the sound itself: Heimdall's, archived only (bridge/speech_policy.rs).
                let wake_sound = self.heard_own_sound(&source, &all, start_ns, end_ns);
                // Echo guard (23 Oct): Heimdall's reply echoed through speakers is its own voice (above); his words over
                // it stay his, without the echo words (pipeline/echo_guard.rs).
                let echo = self.echo_verdict(&source, &all).filter(|v| v.any());
                let utterance_id = format!("{}:{}", self.session.file_name().unwrap().to_string_lossy(), self.active[&source].id);
                // Whose voice it is (mic_voice.rs): his microphone is his only in his voice; Heimdall's own voice is
                // archived only, like its echo; another voice is "Unknown". Over Heimdall's echo, only his kept words
                // are judged.
                // His primary microphone (his print and the thresholds were measured there), and the phone's live
                // microphone on its own audio (night 1130, bug note 2026-11-29T00-19-22).
                let heard = (self.voice_judged(&source) && !wake_sound).then(|| {
                    let start = self.active[&source].start;
                    let words = all.clone();
                    self.mic_voice(&source, &utterance_id, start, end_ns, &words, echo.as_ref())
                });
                let voice = heard.as_ref().map(|h| h.voice);
                // Only Heimdall's own score makes a line Heimdall's: his words over the echo that fail his print are
                // "Unknown", context that never wakes, never thrown away (review 30 Oct).
                // Playback from the Mac's own output heard on a Mac microphone (pipeline/playback.rs, bug note
                // 2026-11-12T12-58-51): the apps' own audio said these words just now, so they are not his (nor
                // Heimdall's own voice: a narrator can sound like it).
                // Never over a line his print verified as his (review 12 Nov: his own voice sent back by a friend's
                // open speakers in a call repeats his words in the app's audio).
                let playback_check = playback_voice(voice, heard.as_ref().and_then(|h| h.scores.as_ref()?.user));
                let playback = !wake_sound && playback_check != Some(heimdall_voice::MicVoice::Owner) && self.playback_on_mic(&source, &all);
                if playback {
                    let _ = self.index.evidence.event("mic_playback", &source, std::slice::from_ref(&utterance_id), end_ns,
                        serde_json::json!({"schema":1,"voice":voice,"words":all.len()}));
                }
                // ---- echo (night 1127, bug note 2026-11-27T19-36-02): the same by its sound (pipeline/playback_echo.rs).
                // The words can be garbled past matching; the sound of the Mac's output is not. Heimdall's own output
                // (a reply, a persona's voice) heard back is Heimdall's; an app's is "Unknown". ----
                let heard_back = if wake_sound || playback || !self.user_source(&source) { None } else { self.line_is_playback(&source, &utterance_id, &all, playback_check) };
                let own_echo = heard_back.as_ref().is_some_and(|e| e.own);
                let playback = playback || heard_back.as_ref().is_some_and(|e| !e.own);
                if let Some(e) = heard_back.as_ref().filter(|e| !e.own) {
                    let app = e.source.as_deref().and_then(|s| self.sources.get(s)).map(display_name);
                    let _ = self.index.evidence.event("mic_playback", &source, std::slice::from_ref(&utterance_id), end_ns,
                        serde_json::json!({"schema":1,"voice":voice,"words":all.len(),"via":"audio","app":app,"correlation":e.m.correlation,"lag_ms":e.m.lag_ms}));
                }
                // ---- end echo ----
                let own_voice = (voice == Some(heimdall_voice::MicVoice::Heimdall) && !playback) || own_echo;
                // A fixed screen command can expose pixels even when no agent send follows.
                // Gate before command inference, using this entire final (including rolled
                // words). Never authorize from a tentative cue or an earlier line id.
                if self.primary_mic(&source) && !command_voice_allowed(
                    self.voice_identity_on(), voice, heard.as_ref().and_then(|h| h.scores.as_ref()?.user), wake_sound || own_voice || playback || echo.is_some(),
                ) {
                    self.reject_voice_commands(&source, &utterance_id, end_ns)?;
                } else {
                    self.commands(&source, &all, true)?;
                    if self.command_inflight.get(&source).copied().unwrap_or(0)>0 {
                        self.command_deferred.entry(source).or_default().push_back(retry_event);
                        return Ok(());
                    }
                }
                if let Some(v) = &echo {
                    self.record_echo(&source, &utterance_id, &all, v);
                }
                // ---- hands (re-review R1): the whole line as heard, before any echo word is left out ----
                #[cfg(feature = "t3native")]
                {
                    let text = listen::Transcript::from_words(all.clone()).text;
                    let line = crate::hand_ask::Heard {
                        source: &source,
                        text: &text,
                        start: all.first().map_or(start_ns, |w| w.start_ns),
                        end: end_ns,
                        his_voice: voice == Some(heimdall_voice::MicVoice::Owner) && echo.is_none(),
                        dictated,
                    };
                    self.hand_line(line, wake_sound || own_voice || playback);
                }
                // ---- end hands ----
                let unknown = voice == Some(heimdall_voice::MicVoice::Unknown) || playback;
                if let Some(v) = &echo {
                    if !v.own() && !own_voice {
                        all = v.kept(&all);
                    }
                }
                let wake_sound = wake_sound || own_voice;
                // ---- room voices (night 1128, room_voice.rs): a voice not his on his microphone gets its voice label
                // (a name or a code), never playback or Heimdall's own voice. ----
                let room = match heard.as_ref().filter(|h| h.voice == heimdall_voice::MicVoice::Unknown && !playback && !wake_sound) {
                    Some(h) => { let quote = listen::Transcript::from_words(all.clone()).text; self.room_voice(&source, &utterance_id, h, &quote, end_ns) }
                    None => None,
                };
                // A final that says the line is not his (another voice, Heimdall's own, playback, its echo, a span
                // not his) undoes an early send's verification of it first (mic_label.rs `final_doubts_early_verdict`):
                // label, authority, Loki and a phone copy's verdict follow the final.
                self.final_doubts_early_verdict(&utterance_id, heard.as_ref(), wake_sound || playback || own_echo);
                // A line on his microphone that is not his (another voice, a listened guest, playback, Heimdall's own
                // voice or its echo, the wake sound) never holds or takes a notch drop (pipeline/drops.rs `not_his`).
                if self.user_source(&source) && (wake_sound || unknown) { self.drops.not_his(&source, end_ns); }
                // Live bug 14 Dec (mic_label.rs): once his print has identified him, a line on his judged microphone
                // shows as his only when a check verified it (this final's verdict, or an early send's). Otherwise it is
                // "Unknown" (or a listened guest's name) only when a check called it someone else's (`unknown` above),
                // and "Unverified" when none did: no verdict is never shown as another person.
                let shown_his = self.shows_as_toby(&source, voice == Some(heimdall_voice::MicVoice::Owner) || self.voice_verified(&utterance_id));
                let speaker = track
                    .as_ref()
                    .map(|t| {
                        self.speaker_names
                            .get(t)
                            .cloned()
                            .unwrap_or_else(|| format!("Speaker {}", t.speaker))
                    })
                    .unwrap_or_else(|| {
                        if wake_sound {
                            "Heimdall".into()
                        } else if unknown {
                            room.clone().unwrap_or_else(|| "Unknown".into())
                        } else if self.user_source(&source) {
                            if shown_his { "User".into() } else { super::mic_label::UNVERIFIED.into() }
                        } else if self.own_audio(&source) {
                            "Heimdall".into()
                        } else if neutral {
                            "Unknown".into()
                        } else if self.is_call(&source) {
                            "Speaker ?".into()
                        } else {
                            "audio".into()
                        }
                    });
                let text = listen::Transcript::from_words(all.clone()).text;
                self.observe_owned(&source,&words)?;
                let u = self.active.remove(&source).unwrap();
                // Settled: its capture's checks are given up (mic_voice.rs rolling).
                self.mic_voice_roll_end(&source);
                let label = self
                    .sources
                    .get(&source)
                    .map_or_else(|| display_name_from_id(&source), display_name);
                let stamp = spoken_wall_ms(end_ns, self.replay);
                let observation = agent::protocol::Observation {
                    id: format!(
                        "{}:{}",
                        self.session.file_name().unwrap().to_string_lossy(),
                        u.id
                    ),
                    timestamp_ms: stamp,
                    source: label.clone(),
                    speaker: speaker.clone(),
                    language: language(&text).into(),
                    text: format!(
                        "{}{}",
                        text,
                        if u.notes.is_empty() {
                            String::new()
                        } else {
                            format!(" {}", u.notes.join(" "))
                        }
                    ),
                };
                let mut segments = vec![ui::Segment::Words(text.clone())];
                segments.extend(
                    u.notes
                        .iter()
                        .map(|s| ui::Segment::Note(s.trim_matches(['[', ']']).into())),
                );
                let line = ui::TranscriptLine {
                    id: u.id,
                    label: Some(ui::Label {
                        source: label,
                        speaker: speaker.clone(),
                    }),
                    segments,
                    is_final: true,
                };
                // Keep one archive row, one decision and one authority verdict. Only
                // the transcript renders independently checked parts of a mixed mic.
                let mic_runs = heard.as_ref().filter(|_| {
                    !playback && !wake_sound && !own_echo && room.is_none() && !shown_his
                        && self.print_identified() && self.voice_identity_on()
                        && !self.app_audible(u.start, end_ns)
                        && self.tools.speech_policy.played_around(u.start, end_ns).is_empty()
                }).and_then(|h| h.display_runs(&all));
                let probe = mic_runs.is_none() && !playback && !wake_sound && !own_echo && !dictated
                    && room.is_none() && !neutral && self.print_identified() && self.voice_identity_on()
                    && !self.app_audible(u.start,end_ns)
                    && self.tools.speech_policy.played_around(u.start,end_ns).is_empty();
                if let Some(runs) = self.discord.get(&source)
                    .map(|d| self.call_word_runs(&all, &source, d.origin)).or(mic_runs) {
                    let mut lines:Vec<_>=runs.iter().map(|r|ui::TranscriptLine {id:u.id,label:Some(ui::Label {source:self.sources.get(&source).map_or_else(||display_name_from_id(&source),display_name),speaker:r.speaker.clone()}),segments:vec![ui::Segment::Words(r.text())],is_final:true}).collect();
                    if let Some(line)=lines.last_mut(){line.segments.extend(u.notes.iter().map(|s|ui::Segment::Note(s.trim_matches(['[',']']).into())));}
                    self.ui(ui::UiUpdate::TranscriptRuns {id:u.id,lines});
                } else {
                    self.ui(ui::UiUpdate::Transcript(line.clone()));
                }
                self.labels.insert(u.id, (line, track.clone()));
                if track.is_none() && !neutral {
                    if let Some(d) = self.discord.get_mut(&source) {
                        d.unlabelled
                            .push((u.id, u.start, end_ns, text.clone(), speaker.clone()));
                        if d.unlabelled.len() > 2048 {
                            d.unlabelled.remove(0);
                        }
                    }
                }
                if self.labels.len() > 2048 {
                    if let Some(k) = self.labels.keys().copied().min() {
                        self.labels.remove(&k);
                    }
                }
                self.finals += 1;
                let audio_spans = vec![];
                let audio = self.audio.get(&source).context("missing final waveform").and_then(|ring| {
                    ensure!(!self.source_cutoffs.get(&source).is_some_and(|cutoff| u.start < *cutoff),
                        "final waveform unavailable across gap");
                    ensure!(end_ns <= ring.start + ring.samples.len() as u64 * 62500,
                        "final waveform end unavailable");
                    // The bounded ring intentionally keeps a tail of long utterances. Natural eviction
                    // is distinct from a gap; use exactly the still-retained, timestamp-aligned PCM.
                    let audio_start = u.start.max(end_ns.saturating_sub(30_000_000_000)).max(ring.start);
                    ring.clip(audio_start, end_ns)
                });
                // A capture gap can lose the waveform but not the words. The decider reads text only (decide/d1.rs) and
                // the agent gets text, so the final goes on as text and the gap is noted in its records (night review
                // L1: 20 Oct 18:28:19 "Uh whether we can run on" was archived but never reached the agent).
                let mut audio_error=None;
                let audio = audio.unwrap_or_else(|e| { audio_error=Some(format!("{e:#}")); vec![0.] });
                let pending_decision = serde_json::json!({"status":"pending_decision"});
                self.index.record(
                    &observation,
                    &source,
                    u.start,
                    end_ns,
                    &all,
                    &u.notes,
                    &pending_decision,
                )?;
                let guard = archive::DiskGuard {
                    live_floor: None,
                    dir: archive::store_root(&self.session),
                    floor: self.settings.free_space_floor_bytes,
                    status: self.disk_status.clone(),
                };
                if !guard.allows(8 * 1024 * 1024) {
                    self.errors += 1;
                    self.note_line("Archival and agent delivery stopped below disk floor; live transcript continues");
                    return Ok(());
                }
                if probe && audio_error.is_none() {
                    if let Err(e) = self.probe_mic(&source,u.id,end_ns,&all,&audio) {
                        eprintln!("mic speaker display unavailable: {e:#}");
                    }
                }
                let mut turn = decide::Turn {
                    id: observation.id.clone(),
                    role: if self.own_audio(&source) || wake_sound {
                        decide::Role::Agent
                    } else if unknown {
                        decide::Role::Other("Unknown".into())
                    } else if self.user_source(&source) && shown_his {
                        decide::Role::Toby
                    } else if self.user_source(&source) {
                        decide::Role::Other(super::mic_label::UNVERIFIED.into())
                    } else {
                        decide::Role::Other(speaker)
                    },
                    transcript: text.clone(),
                    audio: decide::AudioClip::new(audio)?,
                };
                // Some of his words were dictated to Vella: d1 and the agent read them marked (the archive keeps his words).
                if let Some(split) = self.vella_split(&source, &all) {
                    turn.transcript = split.marked;
                }
                if self.own_audio(&source) || wake_sound {
                    let mut record =
                        serde_json::json!({"status":"archive_only","given_to_agent":false,"would_wake":false});
                    if wake_sound { record["reason"] = serde_json::json!(if own_voice { "heimdalls_voice" } else { "wake_sound" }); }
                    if let Some(e) = &audio_error { record["audio_error"] = serde_json::json!(e); }
                    self.index.record(
                        &observation,
                        &source,
                        u.start,
                        end_ns,
                        &all,
                        &u.notes,
                        &record,
                    )?;
                    // Heimdall's final text enters through reply settlement.
                    // Its captured output is archive-only, never another ASR turn.
                    self.decisions += 1;
                    crate::diagnostics::event_stream(&serde_json::json!({"event":"final","dry_run":self.settings.dry_run,"id":observation.id,"source":observation.source,"speaker":observation.speaker,"text":observation.text,"decision":record,"would_wake":false}));
                    return Ok(());
                }
                let given = self.sources.get(&source).is_some_and(crate::context_policy::agent_context);
                if !given {
                    self.index.evidence.event("agent_context_routing", &source, std::slice::from_ref(&observation.id), end_ns,
                        serde_json::json!({"schema":1,"given_to_agent":false,"policy":"archive_and_search_only","observation":observation}))?;
                    let mut record = serde_json::json!({"status":"archive_only","given_to_agent":false,"would_wake":false});
                    if let Some(e) = &audio_error { record["audio_error"] = serde_json::json!(e); }
                    self.decisions += 1; // A completed archive-only disposition, without inference.
                    self.index.record(&observation, &source, u.start, end_ns, &all, &u.notes, &record)?;
                    crate::diagnostics::event_stream(&serde_json::json!({"event":"final","dry_run":self.settings.dry_run,"id":observation.id,"source":observation.source,"speaker":observation.speaker,"text":observation.text,"decision":record,"would_wake":false}));
                    return Ok(());
                }
                if self.is_call(&source) && !text.trim().is_empty() {
                    // speech-policy (night 3): Toby is in a conversation (bridge/speech_policy.rs). Night 1115: only a
                    // live one, a person he named or one he talks with; a stream or video in a call app is not.
                    let named = neutral_named.unwrap_or(false) || track.as_ref().and_then(|t| self.speaker_names.get(t)).is_some_and(|n| !n.starts_with("Speaker ") && n != "Unknown");
                    if self.tools.speech_policy.call_line(end_ns, named) { self.persona_call_started(); }
                    if decide::send::farewell(&text) { self.call_goodbye(end_ns); }
                }
                self.call_final(u.id,&source,u.start,end_ns,&all,&u.notes);
                self.project_call(&source)?;
                // A person in the room Toby listens to counts like him for waking (room_voice.rs).
                let room_guest = room.as_ref().filter(|n| unknown && self.listened.lock().unwrap().contains(*n)).cloned();
                // Night 1130: a verdict another check already gave this line (the Mac's on its phone copy, when the early
                // send took it to phone_wins.rs) is never turned back into his by this final.
                let judged_not_his = matches!(self.line_voice(&observation.id), Some(mic_voice::Line::Unknown | mic_voice::Line::Guest(_)));
                if (voice.is_some() || playback) && !judged_not_his { self.note_line_voice(&observation.id, match room_guest { Some(name) => mic_voice::Line::Guest(name), None if unknown => mic_voice::Line::Unknown, None => mic_voice::Line::Owner }); }
                if voice == Some(heimdall_voice::MicVoice::Owner) && !playback && !judged_not_his { self.note_verified(&observation.id); }
                let final_ = AgentFinal { mic_decision, audio_error, observation, source:source.clone(), start:u.start, end:end_ns, words:all, notes:u.notes, images:u.images, turn, audio_spans, forced, end_of_turn_probability };
                // Setup's last step is a phrase the user says (setup_phrase.rs): their own microphone, their voice.
                // His microphone's line whatever its label (mic_label.rs): Setup's phrase comes before any verdict counts.
                if self.user_source(&source) && !unknown && !wake_sound && !self.own_audio(&source) { self.setup_phrase_line(&final_.observation.text, &final_.turn.audio.samples); }
                // "write …" (pipeline/write_command.rs): his words go at the caret now, by the app; the agent gets the line
                // as context only. Never inside Vella dictation, and never a line already sent early.
                // Loki (pipeline/loki.rs): a line Loki takes (he is on air, or it switches to or from him) is routed
                // before anything of Heimdall's sees it: never written at the caret for Heimdall, never his dictation
                // context.
                #[cfg(not(feature = "public"))]
                let (loki_first, loki_on) = (self.loki_claims(&final_), self.loki().is_some_and(|l| l.private()));
                #[cfg(feature = "public")]
                let (loki_first, loki_on) = (false, false);
                if !dictated && !loki_first && !self.early_sends.contains_key(&final_.observation.id) {
                    if let Some(command) = self.write_command(&source, &final_.turn.role, voice, &text) {
                        return self.write_at_caret(final_, command);
                    }
                }
                if self.is_call(&source) && track.is_none() && !neutral {
                    // Never pass a mixed, undiarized call stream as if it belonged to a named speaker.
                    let status = if self.awaiting_speaker.len() < 64 { "awaiting_diarization" } else { "diarization_backlog_full" };
                    let record = serde_json::json!({"status":status,"given_to_agent":false,"would_wake":false});
                    self.index.record(&final_.observation,&source,final_.start,end_ns,&final_.words,&final_.notes,&record)?;
                    self.index.evidence.event("agent_context_routing",&source,std::slice::from_ref(&final_.observation.id),end_ns,
                        serde_json::json!({"schema":1,"given_to_agent":false,"policy":status,"observation":final_.observation}))?;
                    if self.awaiting_speaker.len() < 64 { self.awaiting_speaker.insert(u.id,final_); }
                    else { self.component_status("call-context",Some("Call context waiting on unavailable speaker labels; retained in archive".into())); }
                } else {
                    if let Some((_permit,through))=self.early_sends.remove(&final_.observation.id) {
                        // Loki took the early send (pipeline/loki.rs): its screenshot is his line's, never Heimdall's
                        // caption or next wake. Loki takes words only, so it is not passed on.
                        #[cfg(not(feature = "public"))]
                        let lokis = self.loki_took_take(&final_.observation.id);
                        #[cfg(feature = "public")]
                        let lokis = false;
                        // The words went out before command inference. A screenshot that arrives now steers the
                        // running turn or waits for the next wake; it never wakes the agent by itself (E9.1). Another
                        // microphone's copy of an utterance (`heard_twice`) carries nothing more.
                        if !lokis && !final_.images.is_empty() && !self.heard_twice.copies.contains(&final_.observation.id) {
                            if self.dispatched_through<through && self.tools.send_context.lock().unwrap().has_pending_through(through) {
                                // Its words are still waiting for their own dispatch, which carries the screenshot.
                                let captured=capture::host_now_ns();
                                self.attachment_stamps.extend(std::iter::repeat_n((through,captured),final_.images.len()));
                                self.attachment_batch.extend(final_.images);
                            } else if let Some(agent)=&self.agent {
                                if let Ok(permit)=agent.wake_permit(self.settings.dry_run) {
                                    let caption=late_screenshot_caption(&final_.observation.text, final_.observation.timestamp_ms);
                                    #[cfg(test)]
                                    self.hooks.late_images.push(caption.clone());
                                    agent.late_images_with_permit(caption,final_.images,permit)?;
                                }
                            }
                        }
                    } else if dictated && loki_on {#[cfg(not(feature = "public"))] self.loki_dictated(final_)?;} else if dictated {self.give_dictated(final_)?;} else {self.admit_or_park(final_)?;}
                }
            }
        }
        Ok(())
    }
    pub(super) fn admit_before_command(&mut self, event: &ListenEvent) -> Result<()> {
        let ListenEvent::FinalUtterance {
            source,
            words,
            start_ns,
            end_ns,
            forced,
            end_of_turn_probability,
            ..
        } = event
        else {
            return Ok(());
        };
        if !self.user_source(source) {
            return Ok(());
        }
        // A queued final can be missing its committed prefix until earlier
        // commands drain. Once identity is active only the normal final may
        // dispatch, after the complete speaker, echo and playback checks.
        if self.voice_identity_on() {
            return Ok(());
        }
        let queued_start = self.command_deferred.get(source).and_then(|events| {
            events.iter().rev().find_map(|e| match e {
                ListenEvent::SpeechStart { host_time_ns, .. } if *host_time_ns <= *start_ns => {
                    Some(*host_time_ns)
                }
                _ => None,
            })
        });
        let separate =
            queued_start.filter(|start| self.active.get(source).is_none_or(|u| *start > u.start));
        let mut all = if let Some(start) = separate {
            self.command_deferred
                .get(source)
                .into_iter()
                .flat_map(|events| events.iter())
                .filter_map(|e| match e {
                    ListenEvent::TranscriptSegment {
                        start_ns, words, ..
                    } if *start_ns >= start => Some(words.clone()),
                    _ => None,
                })
                .flatten()
                .collect()
        } else {
            self.active
                .get(source)
                .map(|u| u.prefix.clone())
                .unwrap_or_default()
        };
        all.extend(words.clone());
        // Heimdall's own sound on his microphone (the wake sound, an acknowledgement) is never sent early; the final
        // archives it (bridge/speech_policy.rs).
        if self.heard_own_sound(source, &all, *start_ns, *end_ns) {
            return Ok(());
        }
        // Echo guard (bug notes 23 Oct 17:34 and 17:36): an early send carries the words the final keeps, never the
        // echo the guard left out. The follow-up window sent the whole echoed reply here before the final filtered it,
        // and an echo of a command or of Heimdall's name must not make this send happen at all.
        let echo = self.echo_verdict(source, &all).filter(|v| v.any());
        if let Some(v) = &echo {
            if v.own() {
                // A sentence registered since `heard_own_sound` made it Heimdall's after all: the final archives it.
                return Ok(());
            }
        }
        let heard_words = all.clone();
        if let Some(v) = &echo {
            all = v.kept(&all);
        }
        let text = listen::Transcript::from_words(all.clone()).text;
        // Words dictated to Vella never send early: only his words outside dictation are matched (pipeline/vella.rs).
        let split = self.vella_split(source, &all);
        let trigger_words = split.as_ref().map_or_else(|| all.clone(), |s| s.kept.clone());
        let trigger_text = listen::Transcript::from_words(trigger_words.clone()).text;
        let timed: Vec<_> = trigger_words.iter().map(screen::TimedWord::from).collect();
        self.tools.speech_status();
        // A "write …" line is never sent early: its final writes it at the caret (pipeline/write_command.rs).
        if self.write_line_waits(source, &text) {
            return Ok(());
        }
        #[cfg(test)]
        if !self.command_test_answers.is_empty() {
            return Ok(());
        }
        let has_command = self.command_inflight.get(source).copied().unwrap_or(0) > 0
            || self.command_candidates.iter().any(|c| c.source == *source)
            || !screen::PhraseMatcher::new(COMMAND_PHRASES)
                .observe_utterance(source, "explicit", &timed, true)
                .is_empty();
        let explicit = !trigger_words.is_empty() && decide::send::explicit_trigger(
            &trigger_text,
            true,
            *end_ns,
            self.tools.send_context.lock().unwrap().finished_ns,
        )
        .is_some();
        if !has_command && !explicit {
            return Ok(());
        }
        // Only his own voice sends early (mic_voice.rs): Heimdall's or another voice waits for the final, which archives
        // or labels it. The final reads this same verdict.
        // ---- night1130 voice-identity: once his print exists, only a voice it verified sends early; anything else
        // (no verdict, a microphone that is never judged) waits for its final, which gives it no authority. ----
        if self.voice_identity_on() && !self.voice_judged(source) {
            return Ok(());
        }
        let mut verified = false;
        if self.voice_judged(source) {
            let start = separate.or_else(|| self.active.get(source).map(|u| u.start)).unwrap_or(*start_ns);
            let utterance = self.active.get(source).filter(|_| separate.is_none()).map(|u| format!("{}:{}", self.session.file_name().unwrap().to_string_lossy(), u.id)).unwrap_or_default();
            let heard = self.mic_voice(source, &utterance, start, *end_ns, &heard_words, echo.as_ref());
            let voice = heard.voice;
            let playback_check = playback_voice(Some(voice), heard.scores.as_ref().and_then(|s| s.user));
            if matches!(voice, heimdall_voice::MicVoice::Heimdall | heimdall_voice::MicVoice::Unknown) {
                return Ok(());
            }
            // ---- echo (night 1127): the Mac's own output heard back never sends early; its final labels it. ----
            if (playback_check != Some(heimdall_voice::MicVoice::Owner) && self.playback_on_mic(source, &heard_words))
                || self.line_is_playback(source, &utterance, &heard_words, playback_check).is_some() {
                return Ok(());
            }
            verified = voice == heimdall_voice::MicVoice::Owner;
            if !verified && self.voice_identity_on() {
                return Ok(());
            }
        }
        // A notch drop still being screened that this line's turn would take, or a final of his parked: the line waits
        // for its final, which parks until the drop is written (pipeline/drops.rs `admit_or_park`).
        if self.drop_holds_early_send(source, *end_ns) {
            return Ok(());
        }
        self.ensure_utterance(source, *start_ns);
        let existing = &self.active[source];
        let (id_number, notes, images) = if let Some(start) = separate {
            let id = *self
                .early_ids
                .entry((source.clone(), start))
                .or_insert_with(|| {
                    let id = self.next_id;
                    self.next_id += 1;
                    id
                });
            (id, vec![], vec![])
        } else {
            (existing.id, existing.notes.clone(), existing.images.clone())
        };
        let id = format!(
            "{}:{}",
            self.session.file_name().unwrap().to_string_lossy(),
            id_number
        );
        if self.early_sends.contains_key(&id) {
            return Ok(());
        }
        if verified { self.note_verified(&id); }
        // Admit text and any pure trigger before submitting this final's command
        // question. An unrelated in-flight model/lock never enters this path.
        let clip = self
            .audio
            .get(source)
            .context("waveform unavailable")
            .and_then(|ring| {
                ring.clip(
                    (*start_ns)
                        .max(end_ns.saturating_sub(30_000_000_000))
                        .max(ring.start),
                    *end_ns,
                )
            });
        let (audio, audio_error) = match clip {
            Ok(a) => (a, None),
            Err(e) => (vec![0.], Some(format!("{e:#}"))),
        };
        let observation = agent::protocol::Observation {
            id: id.clone(),
            timestamp_ms: spoken_wall_ms(*end_ns, self.replay),
            source: self
                .sources
                .get(source)
                .map_or_else(|| display_name_from_id(source), display_name),
            speaker: "User".into(),
            language: language(&text).into(),
            text: if notes.is_empty() {
                text.clone()
            } else {
                format!("{} {}", text, notes.join(" "))
            },
        };
        let final_ = AgentFinal {
            mic_decision: self.user_source(source).then(|| self.tools.speech_policy.mic_decision()),
            audio_error,
            observation,
            source: source.clone(),
            start: *start_ns,
            end: *end_ns,
            words: all,
            notes,
            images,
            turn: decide::Turn {
                id: id.clone(),
                role: decide::Role::Toby,
                transcript: split.map_or(text, |s| s.marked),
                audio: decide::AudioClip::new(audio)?,
            },
            audio_spans: vec![],
            forced: *forced,
            end_of_turn_probability: *end_of_turn_probability,
        };
        // The same permission survives an Off/On transition; it cannot reacquire.
        let admission = self.admit_agent_final(final_)?;
        if separate.is_none() {
            self.active.get_mut(source).unwrap().images.clear();
        }
        self.early_sends.insert(id, admission);
        Ok(())
    }
    /// Persona mode's conductor: the app's one; in tests only the one a test sets, so tests never share it.
    #[cfg(not(feature = "public"))]
    pub(super) fn persona(&self) -> Option<std::sync::Arc<crate::persona::Conductor>> {
        #[cfg(test)]
        return self.hooks.persona.clone();
        #[cfg(not(test))]
        crate::persona::conductor()
    }
    /// A line that goes to a persona in persona mode: Toby's own (his microphones and his phone, `his_mic_line`), whether
    /// or not his voice print verified it (night 1130: kept so, measured: a quarter of his lines get no verdict; an
    /// unverified line still never ends persona mode or picks on a card, `admit_agent_final`). Bug note 2026-11-25T07-26-34: a line of his with no verdict (the encoder late,
    /// a capture gap, a short line) went on to the decider and woke the agent, and the persona never heard it. Another
    /// voice on his microphone, playback from the Mac's own output and Heimdall's own voice are not his (`Line::Unknown`,
    /// or archived before this); call audio, apps and Heimdall's own output are not his microphone.
    #[cfg(not(feature = "public"))]
    pub(super) fn persona_line(&self, source: &str, id: &str) -> bool {
        self.his_mic_line(source, id) && !self.own_audio(source)
    }
    /// Persona mode is on: nothing wakes Heimdall's agent, neither the decider nor a name in a line that is not his (Toby,
    /// 25 Nov 07:39: "The decider only decides when to send it, send it or not."). His return ends the mode first.
    pub(super) fn persona_on(&self) -> bool {
        #[cfg(not(feature = "public"))]
        return self.persona().is_some_and(|c| c.is_on());
        #[cfg(feature = "public")]
        false
    }
    /// A turn went to the persona (spoken or typed): the decider's acknowledgement for it, as for a wake to Heimdall
    /// (bridge/speech_policy.rs, the Wake sound; the island's send arrow), unless Agent is off (dry run, nothing
    /// sent); then the notch shows his line (persona/notch.rs). Whether the sound played.
    #[cfg(not(feature = "public"))]
    pub(super) fn persona_sent(&mut self) -> bool {
        crate::persona::notch::push_with(self.persona().as_deref());
        if self.settings.dry_run {
            return false;
        }
        self.ui(ui::UiUpdate::AgentSent);
        self.tools.speech_policy.wake_sent(capture::host_now_ns())
    }
    /// A live call started: persona mode gives way, with Heimdall's short line.
    pub(super) fn persona_call_started(&self) {
        #[cfg(not(feature = "public"))]
        if let Some(c) = self.persona() { c.call_started(); }
    }
    pub(super) fn drain_command_events(&mut self, source: &str) -> Result<()> {
        if self.command_inflight.get(source).copied().unwrap_or(0) > 0 {
            return Ok(());
        }
        while let Some(e) = self
            .command_deferred
            .get_mut(source)
            .and_then(|q| q.pop_front())
        {
            // The drops saw this event when it first came (`drop_listen` runs before a command check defers it): its
            // replay starts no speech of its own there (pipeline/drops.rs `DropHold::replaying`).
            let was = std::mem::replace(&mut self.drops.replaying, true);
            let replayed = self.listen(e);
            self.drops.replaying = was;
            replayed?;
            if self.command_inflight.get(source).copied().unwrap_or(0) > 0 {
                break;
            }
        }
        Ok(())
    }
    pub(super) fn give_to_agent(&mut self, final_: AgentFinal) -> Result<()> {
        self.admit_agent_final(final_).map(drop)
    }
    pub(super) fn admit_agent_final(
        &mut self,
        final_: AgentFinal,
    ) -> Result<(Option<agent::delivery::DeliveryPermit>, u64)> {
        // ---- night1206 silentsend ---- his turn after a decider send, read as Smart Turn's final for this line comes
        // in (pipeline/silent_send.rs): while it is open, his line steers that run.
        let turn_open = self.turn_at_final(&final_.source);
        // ---- end ----
        // night1110 phone-core (bug note 2026-11-09T07-09-44): while a phone turn is pressed or in flight, the Mac
        // microphone's speech is archived only: it never reaches the decider or the agent, so the Mac hearing what
        // Toby says into the phone cannot wake on it, ack it or take the turn from it (remote.rs). The phone's own live
        // microphone is the phone (phone_mic.rs): never gated by its own turn.
        let gated = self.user_source(&final_.source) && !self.phone_source(&final_.source) && crate::remote::phone_holds_mic();
        // ---- night 1128 phone mic wins (lane E, pipeline/phone_wins.rs): while the phone's open stream hears him, a
        // Mac final waits for the phone's copy, which wins; a phone final settles the Mac finals it repeats. ----
        let Some(mut final_) = self.phone_wins_take(final_, gated)? else { return Ok((None, 0)) };
        // ---- end night 1128 phone mic wins ----
        // Its label follows the voice verdict it has now (mic_label.rs): the Mac's copy may have settled a phone line's.
        self.settle_mic_label(&mut final_)?;
        // Phone listen (phone_listen.rs): Toby's "not now" closes Heimdall's window on the phone at once, on whichever
        // of his microphones heard it first (before `heard_twice` drops the other copy)
        if self.toby_line(&final_.source, &final_.observation.id) { crate::phone_listen::heard_on_phone(&final_.observation.text); }
        // One utterance heard on two microphones reaches the decider and the agent once (`heard_twice`). A gated Mac
        // final is remembered there for the Mac's other microphones, but the phone's own line never matches it.
        if self.archive_heard_twice(&final_, gated)? {
            return Ok((None, 0));
        }
        // A reply returning over a call is still our own audio. Reject whole echoes before
        // Observe and send_context, including unnamed and disabled tracks. Keep mixed speech.
        let call_echo = !gated && !self.user_source(&final_.source) && self.is_call(&final_.source)
            && self.call_echo(&final_.words).is_some_and(|v| v.own());
        if gated || call_echo {
            if call_echo {
                self.index.evidence.event("guest_wake_held", &final_.source, std::slice::from_ref(&final_.observation.id),
                    final_.end, serde_json::json!({"speaker":final_.observation.speaker,"reason":"heimdalls_echo"}))?;
            }
            let reason = if gated { "phone_turn" } else { "heimdalls_echo" };
            let mut record = serde_json::json!({"status":"archive_only","reason":reason,"given_to_agent":false,"would_wake":false});
            if let Some(e) = &final_.audio_error { record["audio_error"] = serde_json::json!(e); }
            self.decisions += 1; // A completed disposition, without inference.
            self.index.record(&final_.observation, &final_.source, final_.start, final_.end, &final_.words, &final_.notes, &record)?;
            crate::diagnostics::event_stream(&serde_json::json!({"event":"final","dry_run":self.settings.dry_run,"id":final_.observation.id,"source":final_.observation.source,"speaker":final_.observation.speaker,"text":final_.observation.text,"decision":record,"would_wake":false}));
            return Ok((None, 0));
        }
        // ---- t3native ---- The agent is down and its card is open (emergency_outage.rs): his words that name one of
        // its choices, and nothing else, are the pick; no decider and no agent is needed.
        #[cfg(feature = "relay-only")]
        // Night 1130 (voice identity): only his verified voice answers a card in his name.
        if final_.images.is_empty() && self.attachment_batch.is_empty() && self.toby_line(&final_.source, &final_.observation.id) && !self.own_audio(&final_.source) && (self.tools.emergency.spoken(&final_.observation.text) || persona_card_spoken(&final_.observation.text)) {
            let record = serde_json::json!({"status":"relay_choice","given_to_agent":false,"would_wake":false});
            self.decisions += 1;
            self.index.record(&final_.observation, &final_.source, final_.start, final_.end, &final_.words, &final_.notes, &record)?;
            crate::diagnostics::event_stream(&serde_json::json!({"event":"final","dry_run":self.settings.dry_run,"id":final_.observation.id,"source":final_.observation.source,"speaker":final_.observation.speaker,"text":final_.observation.text,"decision":record,"would_wake":false}));
            return Ok((None, 0));
        }
        // ---- persona agents (23 Nov, personal edition; persona/mod.rs) ----
        // In persona mode Toby's own turns go straight to the persona's session: no decider, no agent, so none of
        // Heimdall's rules reach it. Every line of his reaches the persona (`persona_line`, night 26 Nov), never call
        // audio, another voice, playback or Heimdall's own audio. Any line of his that names Heimdall ends the mode here,
        // before the persona sees it, and then goes on to Heimdall as always.
        #[cfg(not(feature = "public"))]
        if self.persona_line(&final_.source, &final_.observation.id) {
            if let Some(c) = self.persona() {
                let text = &final_.observation.text;
                // Night 1130 (voice identity): a line his print did not verify never ends persona mode; a return in it
                // is context only (it goes on below, where nothing wakes while the mode is on).
                let unverified_return = !self.toby_line(&final_.source, &final_.observation.id) && c.would_return(text, decide::send::addressed_by_name(text));
                if !unverified_return && c.route(text, decide::send::addressed_by_name(text)) == crate::persona::Route::Persona {
                    // How long ago his speech ended, for the persona's timing lines (23 Nov, speed).
                    let ago = std::time::Duration::from_nanos(capture::host_now_ns().saturating_sub(final_.end));
                    // night1130 review 1130 #6: a line with no verdict reaches him, but never cuts him off.
                    let heard = c.hear_voice(text, Some(ago), self.toby_line(&final_.source, &final_.observation.id));
                    // His words were heard and sent: the same wake sound and send arrow as a turn to Heimdall (Toby,
                    // 23 Nov 19:52: "I was just sitting in silence hoping it was sent to them"), and his line in the
                    // notch's persona panel at once.
                    if heard { self.persona_sent(); }
                    // A skip his earlier talk latched on the persona's last answer ends with these words (night 1127,
                    // bug note 2026-11-27T18-56-00): the persona's answer to them plays.
                    if heard { self.tools.persona_heard(); }
                    let record = serde_json::json!({"status":"persona","given_to_agent":false,"would_wake":false,"given_to_persona":heard});
                    self.decisions += 1;
                    self.index.record(&final_.observation, &final_.source, final_.start, final_.end, &final_.words, &final_.notes, &record)?;
                    crate::diagnostics::event_stream(&serde_json::json!({"event":"final","dry_run":self.settings.dry_run,"id":final_.observation.id,"source":final_.observation.source,"speaker":final_.observation.speaker,"text":final_.observation.text,"decision":record,"would_wake":false}));
                    return Ok((None, 0));
                }
            }
        }
        // ---- end persona agents ----
        // ---- Loki, Heimdall's private mode (pipeline/loki.rs): the switch is decided here, and while Loki is on air no
        // final reaches anything standard (the main index, the decider, the suggester, Heimdall's agent). ----
        #[cfg(not(feature = "public"))]
        if self.loki_route(&final_)? {
            return Ok((None, 0));
        }
        let AgentFinal {
            mic_decision,
            audio_error,
            observation,
            source,
            start,
            end: end_ns,
            words: all,
            notes,
            images,
            turn,
            audio_spans,
            forced,
            end_of_turn_probability,
        } = final_;
        if !self.replay { crate::latency::admitted(&turn.id, &source, end_ns, forced); } // Latency map (lab/latency).
        let archive_observation = observation.clone();
        let mut observation = observation;
        observation.source = self.sources.get(&source).map_or_else(|| display_name_from_id(&source), agent_source_name);
        if turn.transcript != listen::Transcript::from_words(all.clone()).text {
            observation.text = turn.transcript.clone();
            observation.language = language(&observation.text).into();
        }
        if let Some(runs)=self.call_final_runs(&observation.id,&all,&source) {
            (observation.speaker,observation.text)=speech_split::context_text(&runs);
        }
        // What Toby dropped onto the notch while saying this (or just before he started) is part of this turn: his
        // words, then the drop's lines, its images attached, one wake (`drops.rs`). Only the drops bound to this
        // utterance (its source and its final's end, on the capture clock) come with it: never a drop made during
        // newer speech, nor one made once this final was in. The early send, the phone's winning copy and a final a
        // command check held back all arrive here once, so each drop joins once.
        let mut images = images;
        // Only his spoken words count for `listen_to`, never the drop's lines (a guest's "listen to Vim" he dragged in).
        let spoken = observation.text.clone();
        // Words dictated to Vella trigger nothing: his name, "send it", the follow-up window, a stop phrase and
        // `listen_to` read only his words outside dictation (pipeline/vella.rs). Unchanged when none was dictated.
        let (spoken, trigger_text, _stop_words) = match self.vella_split(&source, &all) {
            Some(split) => { let t = listen::Transcript::from_words(split.kept.clone()).text; (t.clone(), Some(t), Some(split.kept)) }
            None => (spoken, None, None),
        };
        // A drop is his own hands' act: it joins any line of his microphones that no check called someone else's when he
        // dropped it as the line was said (night 1130 kept it so; the drop, not the voice, makes the wake); a drop made
        // before the line began, or after it stopped, joins only a line his print verified. A line called someone
        // else's holds none (drops.rs `take_for_turn`, `not_his`).
        let his = self.his_mic_line(&source, &observation.id) && !self.own_audio(&source);
        if !his && self.user_source(&source) { self.drops.not_his(&source, end_ns); }
        let joined = if his {
            let verified = self.toby_line(&source, &observation.id);
            self.drops.take_for_turn(&source, end_ns, verified)
        } else { vec![] };
        for t in &joined {
            let m = &t.message;
            observation.text.push('\n');
            observation.text.push_str(&m.with_speech());
            images.extend(m.images.iter().cloned());
            // Its record never costs the drop: a failure to write it is noted, not returned.
            if let Err(e) = self.index.evidence.event("notch_drop_delivery", "notch", std::slice::from_ref(&observation.id), end_ns, serde_json::json!({"label":m.label,"lines":m.lines,"images":m.images.len(),"joined":true})) {
                eprintln!("notch drop: its joined record was not written: {e:#}");
            }
        }
        // Listening to guests (listen_to.rs): a guest Toby listens to who addresses Heimdall by name wakes it; the
        // agent's copy marks their lines. d1's conversation keeps the plain labels it learned on.
        let guest = self.guest_address(&source, &observation, &all);
        // A listened guest's own line counts like his (Toby, 30 Oct 03:13: "if I say 'listen to Kanan', Kanan should be
        // treated like me"): their mention of the name, "send it" and d1's verdict follow his rules for a call.
        if let Some(name) = self.listened_line(&source, &observation, &all) {
            self.note_line_voice(&observation.id, mic_voice::Line::Guest(name));
        }
        let mut for_agent = observation.clone();
        self.mark_listened(&mut for_agent);
        if self.agent.is_none() {
            match AgentRuntime::start(self.settings.clone(), self.data.clone(), self.session.clone(), self.tools.clone(), self.ui) {
                Ok(agent) => self.agent = Some(agent),
                // The agent never had these words: the drops they took go alone instead, once (drops.rs `restore`).
                Err(e) => {
                    self.drops.restore(joined);
                    return Err(e);
                }
            }
        }
        if let Err(e) = self.agent.as_ref().unwrap().send(Command::Observe(for_agent.clone())) {
            self.drops.restore(joined);
            return Err(e);
        }
        let mut routing = serde_json::json!({"schema":1,"given_to_agent":true,"policy":"microphone_or_call","observation":for_agent,"audio_spans":audio_spans});
        if let Some(g) = &guest { routing["listened_guest"] = serde_json::json!(g); }
        self.index.evidence.event("agent_context_routing", &source, std::slice::from_ref(&observation.id), end_ns, routing)?;
        // One text conversation includes microphone/call finals, typed barriers,
        // and settled final answers. Keep full pending text for delivery.
        self.tools.speech_status();
        // Cards on screen, read before the conversation lock (bridge/questions.rs).
        let card = if self.toby_line(&source, &observation.id) { self.tools.card_state(start, end_ns) } else { crate::bridge::questions::CardState::None };
        let (snapshot, heard_trigger) = {
            let mut context = self.tools.send_context.lock().unwrap();
            // The start lets a wake tell speech that began before a card click from speech after it (bridge/questions.rs).
            let mut observed = serde_json::to_value(&observation)?;
            observed["start_ns"] = serde_json::json!(start);
            context.observe_at(
                &observation.speaker,
                &observation.text,
                end_ns,
                observed,
            );
            let trigger = decide::send::final_trigger_for(
                &decide::names::current(),
                trigger_text.as_deref().unwrap_or(&observation.text),
                self.decider_eligible(&source, &observation.id),
                self.voice_verified(&observation.id) && self.toby_line(&source, &observation.id),
                end_ns,
                context.finished_ns,
            );
            // While a question card is answering, the follow-up window does not bypass d1 (bridge/questions.rs).
            let trigger = crate::bridge::questions::card_trigger(trigger, card);
            // A listened guest's address by name is their request (`Trigger::Guest`), even where their line also
            // counts like his.
            let trigger = guest.as_ref().map(|_| decide::send::Trigger::Guest).or(trigger);
            // 13 Nov (streaming is the phone's only way to talk): his first line on a live stream he started with a
            // press is for Heimdall, as a push-to-talk press is, however short (phone_mic.rs `take_press_line`).
            let trigger = if self.phone_source(&source) && self.toby_line(&source, &observation.id) && crate::phone_mic::take_press_line() {
                Some(decide::send::Trigger::PhonePress)
            } else { trigger };
            self.tools.persist_send_context(&context)?;
            (context.snapshot(), trigger)
        };
        // His microphone's words, by source (never a label that reads "Toby"), for `listen_to` (listen_to.rs).
        if self.toby_line(&source, &observation.id) { self.toby_heard(snapshot.through, &spoken); }
        // His goodbye in a call ends it too ("See ya, sir", 29 Oct 22:27), and so does his "I'm off the call" or "you can
        // talk to me now" (bug 2026-11-04T17-48-24).
        // ---- address ends the call (lane S, night 1113) ----
        // His address by name with nobody else on the call for `ADDRESS_GAP_NS` before his line began ends it too (bug note
        // 2026-11-12T17-36-58: after his Discord call he said "Okay, Hanggal, I'm back." and was held as call talk
        // until the window lapsed). A guest's next line opens it again.
        // Review of the night pass (13 Nov, non-blocker 2): his own talk to the call counts as call talk too, so the
        // address ends the call only after he too was quiet `ADDRESS_GAP_NS`, or when the line says he is back.
        let addressed = decide::send::addressed_by_name(&observation.text);
        let addressed_alone = || addressed
            && self.tools.speech_policy.address_ends_call(start, capture::host_now_ns(), decide::send::says_back(&observation.text));
        if self.toby_line(&source, &observation.id) && self.in_call_at(end_ns) {
            if decide::send::farewell(&observation.text) || decide::send::off_call(&observation.text) || addressed_alone() {
                self.call_goodbye(end_ns);
            } else if !addressed {
                self.tools.speech_policy.toby_call_line(end_ns);
            }
        }
        // ---- end address ends the call ----
        // Night 1115 (Toby 14 Nov 19:03: "Whenever I'm saying something, it should receive in the same way. You
        // shouldn't be less reactive because we are on the call."): his name and "send it" wake at once in a call too,
        // with no wait for d1's verdict (the old `call_trigger_waits`).
        // A drop with his words is for Heimdall, in a call or not.
        let explicit = if joined.is_empty() { heard_trigger } else { Some(decide::send::Trigger::Dropped) };
        // Persona mode: a line that is not his (a listened guest's name, say) never wakes the agent (`persona_on`).
        let explicit = explicit.filter(|_| !self.persona_on());
        // ---- night1206 silentsend ---- his own line within his turn still open after a decider send steers that run,
        // with no ack or sound of its own: at once when it wakes by itself (his name, "send it", a drop), else once d1
        // has judged it send or wait (`complete_send`); a line d1 calls not_for_heimdall is kept as before.
        // A call that began after the turn opened ends its steering (review 7 Dec): in a call the old behaviour stays.
        let steering = turn_open && self.toby_line(&source, &observation.id) && !self.own_audio(&source) && !self.persona_on()
            && !self.in_call_at(end_ns);
        // ---- end ----
        self.pending_text = self
            .tools
            .send_context
            .lock()
            .unwrap()
            .pending_text()
            .lines()
            .map(str::to_owned)
            .collect();
        let captured = capture::host_now_ns();
        self.attachment_stamps
            .extend(std::iter::repeat_n((snapshot.through, captured), images.len()));
        self.attachment_batch.extend(images);
        ensure!(
            self.attachment_batch.len() <= 64,
            "pending screenshot attachment bound exceeded"
        );
        // Archiving a final never waits for model inference. Search and a process
        // restart can see it while its decision is still queued.
        let mut pending = serde_json::json!({
            "schema":1,"status":"decision_pending","given_to_agent":true,"would_wake":explicit.is_some(),"trigger":explicit
        });
        // Delivered as text with its waveform lost to a capture gap (L1): the gap stays visible in the archive and log.
        if let Some(error) = &audio_error { pending["audio_error"] = serde_json::json!(error); }
        self.index.record(&archive_observation,&source,start,end_ns,&all,&notes,&pending)?;
        #[cfg(test)]
        let injected_send = !self.hooks.send.is_empty() || !self.hooks.send_choices.is_empty() || !self.hooks.send_probs.is_empty() || !self.hooks.send_v3.is_empty();
        // Capture authority at admission. Explicit cues queue a wake before any
        // native work; a stale result cannot reacquire an Off/On generation.
        let permit = self
            .agent
            .as_ref()
            .unwrap()
            .wake_permit(self.settings.dry_run)
            .ok();
        if explicit.is_some() && !self.own_audio(&source) {
            // His name or "send it" is for Heimdall, so it may close a card; the follow-up window alone is not
            // (bridge/questions.rs).
            let for_heimdall = explicit.is_some_and(crate::bridge::questions::for_heimdall);
            let speaker = if self.toby_line(&source, &observation.id) { agent::Speaker::Toby } else { agent::Speaker::Other };
            let before = self.dispatched_through;
            let ack = if steering {
                // ---- night1206 silentsend ---- its wake drops no line waiting for the turn's end (bridge/hold.rs).
                self.tools.toby.mark_steer(snapshot.through);
                super::ack::AckPlan::Silent(super::silent_send::TURN_STEER)
            } else {
                self.ack_plan_for(None, trigger_text.as_deref().unwrap_or(&observation.text))
            };
            self.dispatch_pending(&source, &observation.text, snapshot.through, &observation.id, speaker, permit.clone(), for_heimdall, ack)?;
            // Toby's own words may be answered aloud on a call: `dispatch_pending` (night 1115).
            // A listened guest addressed Heimdall by name: it may answer them aloud during the call, as it may Toby.
            if self.dispatched_through > before && explicit == Some(decide::send::Trigger::Guest) {
                self.tools.speech_policy.addressed_wake();
            }
        }
        let mut audio = serde_json::json!({"utterance_id":turn.id,"source_id":source,"start_ns":end_ns.saturating_sub(turn.audio.samples.len() as u64*62500).max(start),"end_ns":end_ns,"rate":16000,"samples":turn.audio.samples.len(),"pcm_sha256":heimdall_archive::hash(&heimdall_archive::audio::pcm_bytes(&turn.audio.samples)),"spans":audio_spans});
        if let Some(error) = &audio_error {
            audio = serde_json::json!({"utterance_id":turn.id,"source_id":source,"unavailable":error,"spans":audio_spans});
        }
        if !audio_spans.is_empty() {
            audio["start_ns"] = audio_spans.first().unwrap()["start_ns"].clone();
            audio["end_ns"] = audio_spans.last().unwrap()["end_ns"].clone();
        }
        // Preserve the original archive text while the model gets any routed suffix.
        let job = send_worker::PendingSend {
            final_: AgentFinal {
                mic_decision,
                audio_error,
                observation: archive_observation,
                source: source.clone(),
                start,
                end: end_ns,
                words: all,
                notes,
                images: vec![],
                turn: turn.clone(),
                audio_spans,
                forced,
                end_of_turn_probability,
            },
            snapshot: snapshot.clone(),
            explicit,
            permit: permit.clone(),
            audio,
            admitted: Instant::now(),
            steers: steering && explicit.is_none(), // night1206 silentsend
        };
        // Preserve the host's explicit wake (including a listened run in a mixed call)
        // and ordinary context. Never fit, queue or score an ineligible final.
        if !self.decider_eligible(&source, &observation.id) {
            self.finish_send(job, None, None, None, false)?;
            self.context.push_back(turn);
            while self.context.len() > 20 { self.context.pop_front(); }
            return Ok((permit, snapshot.through));
        }
        #[cfg(test)]
        let injected = (|| -> Option<send_worker::Answer> {
            if !injected_send {
                return None;
            }
            Some((|| -> send_worker::Answer {
                #[cfg(test)]
                if let Some(ack) = self.hooks.send_v3.pop_front() {
                    let fit = snapshot.fit(|text| Ok(text.len() / 4))?;
                    let probabilities = [("send".into(), 1.), ("wait".into(), 0.), ("not_for_heimdall".into(), 0.)].into();
                    return Ok((fit, decide::send::Prediction { choice: decide::send::Choice::Send, probabilities, input_tokens: 0,
                        output: serde_json::json!({"test":true}), ack }));
                }
                #[cfg(test)]
                if let Some(choice) = self.hooks.send_choices.pop_front() {
                    let fit = snapshot.fit(|text| Ok(text.len() / 4))?;
                    let probabilities = [
                        decide::send::Choice::Send,
                        decide::send::Choice::Wait,
                        decide::send::Choice::NotForHeimdall,
                    ]
                    .into_iter()
                    .map(|c| (c.key().into(), if c == choice { 1. } else { 0. }))
                    .collect();
                    return Ok((
                        fit,
                        decide::send::Prediction {
                            choice,
                            probabilities,
                            input_tokens: 0,
                            output: serde_json::json!({"test":true}),
                            ack: None,
                        },
                    ));
                }
                #[cfg(test)]
                if let Some((send, wait, not_for)) = self.hooks.send_probs.pop_front() {
                    let fit = snapshot.fit(|text| Ok(text.len() / 4))?;
                    let choice = if send >= wait && send >= not_for { decide::send::Choice::Send }
                        else if not_for >= wait { decide::send::Choice::NotForHeimdall } else { decide::send::Choice::Wait };
                    let probabilities = [("send".into(), send), ("wait".into(), wait), ("not_for_heimdall".into(), not_for)].into();
                    return Ok((fit, decide::send::Prediction { choice, probabilities, input_tokens: 0, output: serde_json::json!({"test":true}), ack: None }));
                }
                #[cfg(test)]
                if let Some(p) = self.hooks.send.pop_front() {
                    let fit = snapshot.fit(|text| Ok(text.len() / 4))?;
                    let choice = if p >= 0.5 {
                        decide::send::Choice::Send
                    } else {
                        decide::send::Choice::Wait
                    };
                    return Ok((
                        fit,
                        decide::send::Prediction {
                            choice,
                            probabilities: [
                                ("send".into(), p),
                                ("wait".into(), 1. - p),
                                ("not_for_heimdall".into(), 0.),
                            ]
                            .into(),
                            input_tokens: 0,
                            output: serde_json::json!({"test":true}),
                            ack: None,
                        },
                    ));
                }
                unreachable!()
            })())
        })();
        #[cfg(test)]
        if let Some(result) = injected {
            if std::mem::take(&mut self.hooks.talk_before_verdict) {
                self.listen(ListenEvent::SpeechStart { source: source.clone(), host_time_ns: end_ns + 1 })?;
            }
            self.complete_send(send_worker::CompletedSend {
                job,
                result,
                prompt: None,
                tabs: None,
            })?;
            self.context.push_back(turn);
            while self.context.len() > 20 {
                self.context.pop_front();
            }
            return Ok((permit, snapshot.through));
        }
        // Retain full sentence ownership in the completion even on saturation.
        if self.inference()?.send_full() {
            self.complete_send(send_worker::CompletedSend {
                job,
                result: Err(anyhow::anyhow!(
                    "send decision backlog full; sentence retained"
                )),
                prompt: None,
                tabs: None,
            })?;
        } else {
            self.inference()?.submit(job)?;
        }
        self.context.push_back(turn);
        while self.context.len() > 20 {
            self.context.pop_front();
        }
        Ok((permit, snapshot.through))
    }
    // ---- hands (re-review R1): his lines as the hand bar's ask reads them (`crate::hand_ask`) ---- (Heimdall T3 only)
    /// A finished line. `not_his`: Heimdall's own sound or an app's playback, which neither asks nor takes back.
    #[cfg(feature = "t3native")]
    fn hand_line(&self, line: crate::hand_ask::Heard<'_>, not_his: bool) {
        if !self.user_source(line.source) {
            return;
        }
        let mut ask = self.tools.hand_ask.lock().unwrap();
        ask.finished(line.source);
        if !not_his {
            ask.heard(line);
        }
    }
    /// Words being said: an ask waits for their end ("turn on hand actions … no, not yet").
    #[cfg(feature = "t3native")]
    fn hand_talking(&self, source: &str, words: &[Word]) {
        let Some(first) = words.first() else { return };
        if !self.user_source(source) || !self.tools.hand_ask.lock().unwrap().waits() || self.echo_verdict(source, words).is_some_and(|v| v.own()) {
            return;
        }
        self.tools.hand_ask.lock().unwrap().talking(source, first.start_ns, capture::host_now_ns());
    }
    // ---- end hands ----
    pub(super) fn ensure_utterance(&mut self, s: &str, ns: u64) {
        if !self.active.contains_key(s) {
            let id = self.next_id;
            self.next_id += 1;
            self.active.insert(
                s.into(),
                Utterance {
                    id,
                    start: ns,
                    ..Default::default()
                },
            );
        }
    }
    pub(super) fn archive_waiting_calls(&mut self, source: &str, reason: &str) {
        let ids: Vec<_> = self
            .awaiting_speaker
            .iter()
            .filter(|(_, f)| f.source == source)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            let f = self.awaiting_speaker.remove(&id).unwrap();
            let record =
                serde_json::json!({"status":reason,"given_to_agent":false,"would_wake":false});
            let result = (|| -> Result<()> {
                self.index.record(
                    &f.observation,
                    source,
                    f.start,
                    f.end,
                    &f.words,
                    &f.notes,
                    &record,
                )?;
                self.index.evidence.event("agent_context_routing",source,std::slice::from_ref(&f.observation.id),f.end,serde_json::json!({"schema":1,"given_to_agent":false,"policy":reason,"observation":f.observation}))
            })();
            if let Err(e) = result {
                eprintln!("Archive undelivered call: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::late_screenshot_caption;
    /// E9.1 (18 Oct 17:44:56): the caption names the words and their time, so the steered screenshot is attributable.
    #[test]
    fn a_late_screenshot_caption_names_its_words_and_their_clock_time() {
        let said = 1_792_338_296_000; // 17:44:56 CEST on 18 Oct 2026
        assert_eq!(late_screenshot_caption("look at the screen right now", said),
            format!("Screenshot for \"look at the screen right now\" ({})", agent::clock::local_hms(said)));
        assert!(late_screenshot_caption("look", said).ends_with(&format!("({})", agent::clock::local_hms(said))));
    }
}

// ---- public-t3 (merge 1202) ---- The outage card's spoken pick is the relay-only agent's; a persona's account card
// (persona/choice.rs) is Heimdall T3's alone, so the public relay-only build has none.
#[cfg(feature = "t3native")]
fn persona_card_spoken(words: &str) -> bool { crate::persona::choice::chooser().is_some_and(|c| c.spoken(words)) }
#[cfg(all(feature = "relay-only", not(feature = "t3native")))]
fn persona_card_spoken(_: &str) -> bool { false }
// ---- end public-t3 ----
/// The wall time (ms) a line's speech ended at host instant `end_ns`, read against the clocks now. A final that is
/// transcribed late (a backlog, a slow model) keeps the time it was said, not the time it arrived (bug note
/// 2026-12-01T15-22-26). The host clock stops while the Mac sleeps, so this holds unless it slept between the speech
/// and its final.
/// A replay's speech ends on its own clock (a recording's, a test's from zero), never the Mac's since-boot clock, so
/// it keeps its arrival time. Back-dating it read its end as "uptime ago": in the first six hours after a boot that is
/// under `SPOKEN_LAG_MAX_NS`, so a replayed line was dated up to hours back and dropped from the wake as older than 30
/// minutes (5 Dec 2026: nine pipeline tests failed from half an hour after the 17:32 reboot).
fn spoken_wall_ms(end_ns: u64, replay: bool) -> u64 {
    if replay { return agent::now_ms(); }
    spoken_wall_at(agent::now_ms(), capture::host_now_ns(), end_ns)
}
/// The longest a final may trail its speech and still be back-dated: an end further back is not on this host clock (a
/// replay, a test's fake clock) and keeps its arrival time.
const SPOKEN_LAG_MAX_NS: u64 = 6 * 3600 * 1_000_000_000;
pub(crate) fn spoken_wall_at(now_ms: u64, host_now_ns: u64, end_ns: u64) -> u64 {
    let lag = host_now_ns.saturating_sub(end_ns);
    if lag > SPOKEN_LAG_MAX_NS { return now_ms; }
    now_ms.saturating_sub(lag / 1_000_000)
}
#[cfg(test)]
mod spoken_wall_tests {
    /// Bug note 2026-12-01T15-22-26: a batch finalized 85 minutes after it was said is labelled with when it was said.
    #[test]
    fn a_late_batch_keeps_the_time_it_was_said() {
        let now_ms = 1_796_133_545_000; // 1 Dec 14:59:05 local, when the batch arrives
        let host_now = 1_000_000_000_000_000;
        let said = host_now - 85 * 60 * 1_000_000_000; // its speech ended 85 minutes earlier on the host clock
        assert_eq!(super::spoken_wall_at(now_ms, host_now, said), now_ms - 85 * 60 * 1000);
        // A live final (ended just now) keeps now; an end past now never moves the label into the future.
        assert_eq!(super::spoken_wall_at(now_ms, host_now, host_now), now_ms);
        assert_eq!(super::spoken_wall_at(now_ms, host_now, host_now + 5_000_000_000), now_ms);
        // An end that is not on this host clock (a replay, a fake clock days back) keeps the arrival time.
        assert_eq!(super::spoken_wall_at(now_ms, host_now, 30_000_000_000), now_ms);
    }

    /// 5 Dec 2026: 54 minutes after a reboot, a replay's line that ended 2.5 s into its own clock read as said 54 minutes
    /// ago (the lag guard only catches six hours and more) and the wake dropped it as older than 30 minutes. A replay
    /// pipeline keeps the arrival time whatever the uptime; live capture still back-dates.
    #[test]
    fn a_replay_keeps_its_arrival_time_whatever_the_uptime() {
        let now_ms = 1_796_491_297_000;
        let uptime = 54 * 60 * 1_000_000_000; // the since-boot clock 54 minutes after a boot
        assert_eq!(super::spoken_wall_at(now_ms, uptime, 2_500_000_000), now_ms - (uptime - 2_500_000_000) / 1_000_000, "why a replay must not go through it");
        let before = agent::now_ms();
        let stamp = super::spoken_wall_ms(2_500_000_000, true);
        assert!(stamp >= before && stamp <= agent::now_ms(), "{stamp} not the arrival time");
    }
}
