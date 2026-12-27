//! Toby's live labels for the decider (29 Oct 22:32): "I don't want to call your name every time … Backslash: if you
//! haven't woken up, I press it and you are forced to wake up, so I decide for the decider, and that goes to the
//! training data. Quote: … you make a suggestion from the current conversation. So I'm labelling in real time when you
//! should have woken up or suggested."
//!
//! - ⌃⌘\ (`UiAction::ForceWake`): everything said since the last wake goes to the agent at once, as his own wake, and
//!   the latest unsent line (his, else anyone's) is labelled `send` with the exact decider input V5 saw for it.
//! - ⌃⌘' (`UiAction::ForceSuggest`): a suggestion pass starts now, past the pacing, and the latest decided line is
//!   labelled `suggest` with V5's exact suggest input for it (asked once more on the snapshot V5 saw).
//!
//! - The island's Stop while Heimdall speaks (`UiAction::StopSpeaking`, 5 Nov: "a click-to-stop … A Stop press is also
//!   training signal: this moment wasn't for Heimdall"): the voice stops at once, and the line whose `send` woke the
//!   agent last is labelled `not_for_heimdall` (source `user-stop`); a reply no decider line woke leaves a `speak` row.
//!
//! Labels are JSON lines in the archive's `decider-v6-labels.jsonl` (`LABELS_FILE`; format in docs/decision-chain.md).
//! A line whose send decision is still running when a key is pressed is labelled when it lands.
use super::*;
use serde_json::{json, Value};

/// In the archive store, beside the index: the Decider V6 labels Toby gives with the two keys.
pub(crate) const LABELS_FILE: &str = "decider-v6-labels.jsonl";
/// The labelled source, as the training data names it (`toby-hotkey` in rows written before 14 Nov).
pub(crate) const LABEL_SOURCE: &str = "user-hotkey";
/// The island's Stop, as the training data names it (`toby-stop` in rows written before 14 Nov).
pub(crate) const STOP_SOURCE: &str = "user-stop";
/// Decided lines kept for a key press (a minute or two of talk).
const KEPT: usize = 16;

/// One line's send decision, as V5 saw it.
#[derive(Clone)]
pub(super) struct Decided {
    seq: u64,
    id: String,
    source: String,
    speaker: String,
    text: String,
    record: Value,
    snapshot: decide::send::Snapshot,
}

#[derive(Default)]
pub(super) struct Hotkeys {
    decided: VecDeque<Decided>,
    /// Wake labels waiting for their line's send decision: the line, whether the wake went out, the other lines it carried.
    wake_waits: VecDeque<(u64, bool, Vec<String>)>,
    /// Suggest labels waiting for their line's send decision.
    suggest_waits: VecDeque<u64>,
    /// Lines a Stop already labelled `not_for_heimdall` (once per line, newest last, at most `KEPT`).
    stop_labelled: VecDeque<String>,
    /// When words last went to the agent (`sent`): the wake key pressed just after confirms them.
    sent_at_ns: u64,
}
// ---- wake key confirms (bug note 2026-11-21T20-13-04) ----
/// The wake key this soon after words went out found nothing unsent because they already went: it confirms with the
/// wake sound (22 Nov 00:58:37.981: the decider woke 243 ms before the key, and the key was silent).
const JUST_SENT_NS: u64 = 5_000_000_000;
impl Hotkeys {
    pub(super) fn sent(&mut self, now_ns: u64) { self.sent_at_ns = now_ns.max(1); }
    fn just_sent(&self, now_ns: u64) -> bool { self.sent_at_ns > 0 && now_ns.saturating_sub(self.sent_at_ns) <= JUST_SENT_NS }
}
// ---- end wake key confirms ----

impl Pipeline {
    pub(crate) fn labels_path(&self) -> PathBuf {
        crate::archive::store_root(&self.session).join(LABELS_FILE)
    }
    fn write_label(&self, label: Value) {
        let path = self.labels_path();
        let line = format!("{label}\n");
        let written = (|| -> std::io::Result<()> {
            if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
            use std::io::Write;
            std::fs::OpenOptions::new().create(true).append(true).open(&path)?.write_all(line.as_bytes())
        })();
        match written {
            Ok(()) => eprintln!("hotkey: labelled {} {} ({})", label["task"].as_str().unwrap_or(""), label["utterance_id"].as_str().unwrap_or("-"), path.display()),
            Err(e) => eprintln!("hotkey: label not written to {}: {e}", path.display()),
        }
    }
    /// After a line's send decision (`record`, the `send_decision` evidence): kept for a key press, and labelled now if
    /// a key was pressed while it was being decided.
    pub(super) fn hotkey_decided(&mut self, source: &str, snapshot: &decide::send::Snapshot, id: &str, record: &Value) {
        let Some(line) = snapshot.pending.iter().find(|t| t.seq == snapshot.through) else { return };
        let d = Decided { seq: line.seq, id: id.into(), source: source.into(), speaker: line.speaker.clone(), text: line.text.clone(),
            record: record.clone(), snapshot: snapshot.clone() };
        self.hotkeys.decided.push_back(d.clone());
        while self.hotkeys.decided.len() > KEPT { self.hotkeys.decided.pop_front(); }
        // A line decided later than these never will be: their waits are dropped (bounded either way).
        if let Some(i) = self.hotkeys.wake_waits.iter().position(|w| w.0 == d.seq) {
            let (_, woke, others) = self.hotkeys.wake_waits.remove(i).unwrap();
            self.write_label(send_label(Some(&d), &d.text, &d.id, woke, &others));
        }
        self.hotkeys.wake_waits.retain(|w| w.0 > d.seq);
        let suggest = self.hotkeys.suggest_waits.contains(&d.seq);
        self.hotkeys.suggest_waits.retain(|s| *s > d.seq);
        if suggest {
            self.suggest_label(d);
        }
    }
    /// ⌃⌘\: wake the agent with everything unsent, as Toby's own wake, and label the latest unsent line `send`.
    pub(super) fn force_wake(&mut self) -> Result<()> {
        let snap = self.tools.send_context.lock().unwrap().snapshot();
        let unsent: Vec<_> = snap.pending.iter().filter(|t| t.seq > self.dispatched_through).cloned().collect();
        let Some(last) = unsent.iter().max_by_key(|t| t.seq).cloned() else {
            eprintln!("hotkey: wake pressed with nothing said since the last wake");
            // Bug note 2026-11-21T20-13-04: his words already went (the decider was quicker): the key says so with the
            // sound (one Tink if it still sounds). With nothing sent there is nothing to confirm, and the log says why.
            let now = capture::host_now_ns();
            if !self.settings.dry_run {
                if self.hotkeys.just_sent(now) { self.tools.speech_policy.wake_sent(now); }
                else { self.tools.speech_policy.wake_skipped("the wake key found nothing to send"); }
            }
            return Ok(());
        };
        // The line he meant: his latest unsent one, else the latest of anyone's. His line shown unverified (mic_label.rs)
        // is still his to carry.
        let id_of = |t: &decide::send::TextTurn| t.observation.as_ref().and_then(|o| o["id"].as_str()).unwrap_or_default().to_owned();
        let labelled = unsent.iter().filter(|t| t.speaker == "User" || self.unverified_his(&t.speaker, &id_of(t))).max_by_key(|t| t.seq).cloned().unwrap_or_else(|| last.clone());
        let claimed = self.unverified_his(&labelled.speaker, &id_of(&labelled));
        let decided = self.hotkeys.decided.iter().find(|d| d.seq == labelled.seq).cloned();
        let source = decided.as_ref().map(|d| d.source.clone())
            .or_else(|| self.hotkeys.decided.iter().find(|d| d.seq == last.seq).map(|d| d.source.clone()))
            .unwrap_or_default();
        let permit = self.agent.as_ref().and_then(|a| a.wake_permit(self.settings.dry_run).ok());
        let before = self.dispatched_through;
        // His key is his own deliberate wake (bug note 2026-11-21T20-13-04): the wake sound plays at once, never held
        // for the decider's ack plan. `ack_plan(None)` was `AckPlan::Later` with every shipped decider, which deferred
        // the sound to `defer_ack`'s timer, and that skipped it whenever he was still talking (he often is when he
        // presses it). No ack line either: the sound is the answer to the key.
        let ack = super::ack::AckPlan::Silent(super::ack::FORCED_WAKE);
        self.dispatch_pending(&source, &last.text, last.seq, &id_of(&last), agent::Speaker::Toby, permit, true, ack)?;
        let woke = self.dispatched_through > before;
        // His key is his address (bug note 2026-11-05T02-32-17, night 1111): on 9 Nov 14:16:14 and 14:23:36 the replies to his
        // ⌃⌘\ wakes in a Discord call were held silent "in a call" and dropped stale; they may answer aloud, in a gap.
        if woke { self.tools.speech_policy.addressed_wake(); }
        // Bug note 2026-12-06T21-17-22 (20:53:53, a `held_not_user` line he pushed through): the line he meant reached
        // the agent, so the chat shows it as his turn, with the `wait` words just before it, like a decider's send.
        if woke && (labelled.speaker == "User" || claimed) {
            // His key claimed his unverified line: it shows as his from now on (mic_label.rs).
            if claimed {
                let line_source = self.hotkeys.decided.iter().find(|d| d.seq == labelled.seq).map(|d| d.source.clone());
                if let Some(s) = line_source {
                    if let Err(e) = self.show_mic_line_as(&s, &id_of(&labelled), decide::names::USER_LABEL) { eprintln!("hotkey: label not written: {e:#}"); }
                }
            }
            if let Err(e) = self.index.carried(&id_of(&labelled), "wake_key") { eprintln!("hotkey: carried mark not written: {e:#}"); }
            crate::chat_history::voice_decided(agent::now_ms());
        }
        let others: Vec<String> = unsent.iter().filter(|t| t.seq != labelled.seq).map(id_of).collect();
        self.index.evidence.event("hotkey", "heimdall", &[id_of(&labelled)], capture::host_now_ns(),
            json!({"schema":1,"key":"wake","woke":woke,"through":last.seq,"lines":unsent.len()}))?;
        if !woke { eprintln!("hotkey: wake pressed; the agent is off or stopped, nothing was sent"); }
        match decided {
            Some(d) => self.write_label(send_label(Some(&d), &d.text, &d.id, woke, &others)),
            // Still being decided: labelled when its decision lands, with exactly what V5 saw.
            None if self.send_worker.as_ref().is_some_and(|o| o.send_busy()) => self.hotkeys.wake_waits.push_back((labelled.seq, woke, others)),
            // Heard before this launch (live 29 Oct 23:00): its decision is only in the archive; labelled now without it.
            None => {
                let mut label = send_label(None, &labelled.text, &id_of(&labelled), woke, &others);
                label["speaker"] = json!(labelled.speaker);
                label["decision"] = json!("unavailable: heard before this launch");
                self.write_label(label);
            }
        }
        Ok(())
    }
    /// The island's Stop: the voice and what is queued stop now (lines held for after a call go too) through
    /// `Tools::stop_pressed` (the agent's turn goes on; Toby, 5 Nov: Stop cuts speech, it does not cancel work), and
    /// the line the decider woke the speaking run for is labelled `not_for_heimdall`, the press's only decider-v6 line.
    /// Labelled only when Heimdall was speaking at the press, only the line that woke or steered the run whose reply
    /// was cut (no label for a reply a T3 result or notice woke, a typed message, a wake key or a relaunch since), and
    /// once per line however often Stop is pressed (review 5 Nov: it labelled the newest kept send line however old,
    /// with nothing playing, once per press).
    pub(super) fn stop_press(&mut self) -> Result<()> {
        let press = self.tools.stop_pressed();
        // Mac reply speech routing: a Mac line's audio already sent to the phone's AirPods stops too (one
        // `speak_stop {reason:"mac_stop"}`; the phone's Stop never comes back through here).
        crate::remote::speech_route::mac_stop();
        // A persona's line (persona mode): the moment says nothing about Heimdall, so no label (review 23 Nov).
        if press.persona {
            self.index.evidence.event("hotkey", "heimdall", &[], capture::host_now_ns(),
                json!({"schema":1,"key":"stop","speaking":press.playing,"labelled":false,"label_task":null,"persona":true}))?;
            return Ok(());
        }
        let line = press.run.as_ref().and_then(|r| r.line.clone()).filter(|_| press.playing);
        let fresh = line.as_ref().is_some_and(|l| !self.hotkeys.stop_labelled.contains(l));
        let woke = line.filter(|_| fresh)
            .and_then(|l| self.hotkeys.decided.iter().rev().find(|d| d.id == l && d.record["outcome"].as_str() == Some("send")).cloned());
        let again = !fresh && press.run.as_ref().is_some_and(|r| r.line.is_some());
        // Bug note 2026-11-05T02-32-17 item 4 (night 1111): every press while Heimdall speaks is a training signal. 3 of
        // the 4 presses from 7 to 10 Nov cut a reply no decider line woke (a held line replayed, a goals or T3 run) and
        // left nothing in the labels store; such a press now leaves a `speak` row (the moment was not one to speak in).
        let task = if woke.is_some() { Some("send") } else if press.playing && !again { Some("speak") } else { None };
        let ids: Vec<String> = woke.iter().map(|d| d.id.clone()).collect();
        self.index.evidence.event("hotkey", "heimdall", &ids, capture::host_now_ns(),
            json!({"schema":1,"key":"stop","speaking":press.playing,"labelled":woke.is_some(),"label_task":task}))?;
        match woke {
            Some(d) => {
                self.hotkeys.stop_labelled.push_back(d.id.clone());
                while self.hotkeys.stop_labelled.len() > KEPT { self.hotkeys.stop_labelled.pop_front(); }
                let mut label = send_label(Some(&d), &d.text, &d.id, true, &[]);
                label["label"] = json!("not_for_heimdall");
                label["source"] = json!(STOP_SOURCE);
                label["speaking"] = json!(true);
                self.write_label(label);
            }
            None if !press.playing => eprintln!("hotkey: Stop pressed with nothing playing; nothing labelled"),
            None if again => eprintln!("hotkey: Stop pressed again on the same run; labelled once already"),
            None => {
                eprintln!("hotkey: Stop pressed; the speech cut was not an answer to a line the decider sent; labelled as a moment not to speak");
                self.write_label(speak_label(&press.spoken, press.in_call, press.run.as_ref().and_then(|r| r.line.clone()), self.tools.speech_policy.run_words()));
            }
        }
        Ok(())
    }
    /// ⌃⌘': a suggestion pass now, and the current line labelled `suggest`.
    pub(super) fn force_suggest(&mut self) -> Result<()> {
        let latest = self.tools.send_context.lock().unwrap().snapshot().pending.iter().map(|t| t.seq)
            .chain(self.hotkeys.decided.back().map(|d| d.seq)).max();
        match (self.hotkeys.decided.back().cloned(), latest) {
            (Some(d), Some(seq)) if d.seq >= seq => self.suggest_label(d),
            (_, Some(seq)) => if !self.hotkeys.suggest_waits.contains(&seq) { self.hotkeys.suggest_waits.push_back(seq) },
            (_, None) => eprintln!("hotkey: suggest pressed with no line heard yet; nothing to label"),
        }
        self.index.evidence.event("hotkey", "heimdall", &[], capture::host_now_ns(), json!({"schema":1,"key":"suggest"}))?;
        Ok(())
    }
    /// V5's suggest question once more on the snapshot it saw for `d`, so the label carries its exact input and answer.
    fn suggest_label(&mut self, d: Decided) {
        let snapshot = d.snapshot.clone();
        #[cfg(test)]
        let text = d.text.clone();
        let done = move |p: &mut Pipeline, result: Result<(decide::send::Fitted, decide::suggest::Suggestion)>| -> Result<()> {
            let (input, v5) = match result {
                Ok((fitted, s)) => (fitted.request, json!({"yes":s.yes,"choice":s.choice})),
                Err(e) => (Value::Null, json!({"error":format!("{e:#}")})),
            };
            p.write_label(json!({"schema":1,"task":"suggest","label":"yes","source":LABEL_SOURCE,"at_ms":agent::now_ms(),
                "utterance_id":d.id,"speaker":d.speaker,"text":d.text,"line_source":d.source,"decider_input":input,"v5":v5}));
            Ok(())
        };
        #[cfg(test)]
        if let Some(yes) = self.hooks.suggest.pop_front() {
            let s = decide::suggest::Suggestion { yes, choice: yes >= 0.5, input_tokens: 0, output: json!({"test":true}) };
            let fitted = decide::send::Fitted { request: json!({"test_request":text}), context_tokens: 0, dropped_turns: 0, pending_truncated: false };
            let _ = done(self, Ok((fitted, s)));
            return;
        }
        let queued = self.inference().and_then(|owner| owner.request(0, snapshot.token_bound(),
            move |state| {
                let urgent = state.urgent.clone();
                state.decider().and_then(|d| d.suggest_decision_interruptible(&snapshot, &urgent))
            },
            done,
        ));
        if let Err(e) = queued {
            eprintln!("hotkey: suggest label not asked: {e:#}");
        }
    }
}

/// A Stop that cut a reply no decider line woke (a T3 result, a notice, a typed message, a replayed held line): task
/// `speak`, label `not_for_heimdall`, with what was cut, whether Toby was in a call, the run's waking line (an id the
/// archive knows, when one of his lines woke it without a decider `send`) and his words that woke it, if any.
fn speak_label(spoken: &[String], in_call: bool, line: Option<String>, words: Option<String>) -> Value {
    json!({"schema":1,"task":"speak","label":"not_for_heimdall","source":STOP_SOURCE,"at_ms":agent::now_ms(),"speaking":true,
        "spoken":spoken,"in_call":in_call,"utterance_id":line,"words":words})
}

/// A `send` label for line `d` (None: its decision never came), and V5's own verdict on it.
fn send_label(d: Option<&Decided>, text: &str, id: &str, woke: bool, others: &[String]) -> Value {
    let r = d.map(|d| &d.record);
    let get = |k: &str| r.map_or(Value::Null, |r| r[k].clone());
    json!({"schema":1,"task":"send","label":"send","source":LABEL_SOURCE,"at_ms":agent::now_ms(),
        "utterance_id":id,"speaker":d.map(|d| d.speaker.as_str()),"text":text,"line_source":d.map(|d| d.source.as_str()),
        "decider_input":get("prompt"),
        "v5":{"choice":get("choice"),"probabilities":get("probabilities"),"outcome":get("outcome"),"trigger":get("trigger"),"d1_gate":get("d1_gate")},
        "woke":woke,"also_sent":others})
}
