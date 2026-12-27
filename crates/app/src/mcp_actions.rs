//! Narrow host attachment points for the Pi supervisor and island UI owners.
use agent::{
    actions::{ActionSink, Actions, Notice, Question},
    delivery::DeliveryPermit,
};
use t3::{Client, Workers};
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
/// The computer tool's answer or refusal with the user's name filled (its crate writes `{user}`, having no settings):
/// here, before the scoped relay log or any result records it (review 14 Nov).
fn computer_named(r: Result<String>) -> Result<String> {
    let names = agent::identity::current();
    r.map(|line| agent::identity::tokens(&line, &names)).map_err(|e| anyhow::anyhow!("{}", agent::identity::tokens(&format!("{e:#}"), &names)))
}
/// What a `speak` call is told after the user pressed Stop on this run's speech.
fn stopped_run() -> String {
    format!("STOPPED: {} pressed Stop on your speech in this turn, so the rest of it is shown on the island, not said. Do not repeat it aloud unless they ask.", agent::identity::user())
}
/// A persona's line in persona mode (`persona::AppVoice`, op `persona:<key>:<id>`): never a run's reply.
/// Heimdall's own short lines about persona mode (`PERSONA_NOTE_OP`) count the same way: no run's reply, and Stop on
/// one stops that line only.
pub(crate) fn is_persona_op(op: &str) -> bool { op.starts_with(PERSONA_OP) || op.starts_with(PERSONA_NOTE_OP) }
/// The op prefix of a persona's line.
pub(crate) const PERSONA_OP: &str = "persona:";
/// Who speaks a persona's line (`persona:<key>:<id>`), for the conversation record: his display name. None for any other
/// line (Heimdall's own, persona-note lines included).
pub(crate) fn persona_speaker(op: &str) -> Option<String> {
    let key = op.strip_prefix(PERSONA_OP)?.split(':').next().filter(|k| !k.is_empty())?;
    #[cfg(not(feature = "public"))]
    return Some(crate::persona::speaker(key));
    #[cfg(feature = "public")]
    Some(key.to_owned())
}
/// The op prefix of Loki's lines (loki/host.rs `LokiHost::say`): his speech job is his own, never a run reply of
/// Heimdall's, never held in Heimdall's queue nor told to Heimdall's agent or conversation.
pub(crate) const LOKI_OP: &str = "loki:";
pub(crate) fn is_loki_op(op: &str) -> bool { op.starts_with(LOKI_OP) }
/// The op prefix of Heimdall's own line about persona mode (a failed turn, the mode ending by itself).
pub(crate) const PERSONA_NOTE_OP: &str = "persona-note:";
type Delivery = Arc<dyn Fn(&str, &str, &DeliveryPermit) -> Result<()> + Send + Sync>;
type Reload = Arc<dyn Fn(&str, &DeliveryPermit) -> Result<()> + Send + Sync>;
type Ask = Arc<dyn Fn(&Question, &DeliveryPermit) -> Result<()> + Send + Sync>;
fn connection_expiry(id: &str) -> Option<u64> {
    id.strip_prefix("t3-connect-expiry:")?.rsplit(':').next()?.parse().ok()
}
fn island_notice(n: &Notice) -> ui::agent_notice::AgentNotice {
    use ui::agent_notice::{AgentNotice, NoticeAction, NoticeKind};
    AgentNotice {
        id: n.id.clone(), text: n.text.clone(), outcome: None,
        expires_ms: connection_expiry(&n.id),
        kind: NoticeKind::parse(&n.kind),
        action: if n.text.starts_with("Connect T3") { Some(NoticeAction::ConnectT3) } else { None },
        detail: n.detail.as_ref().and_then(detail),
    }
}
/// `island_notice.detail` (validated by the contract) for the island's pull-down.
fn detail(v: &Value) -> Option<ui::agent_notice::Detail> {
    use ui::agent_notice::Detail;
    let strings = |a: &Value| -> Option<Vec<String>> { a.as_array()?.iter().map(|x| x.as_str().map(str::to_owned)).collect() };
    match v["type"].as_str()? {
        "text" => Some(Detail::Text(v["text"].as_str()?.to_owned())),
        "table" => Some(Detail::Table { headers: strings(&v["headers"])?, rows: v["rows"].as_array()?.iter().map(strings).collect::<Option<_>>()? }),
        "svg" => Some(Detail::Svg(v["svg"].as_str()?.to_owned())),
        "image" => Some(Detail::Image { archive_id: v["archive_id"].as_str()?.to_owned() }),
        _ => None,
    }
}
#[cfg(test)]
mod ui_gap_tests {
    #[test]
    fn expiry_is_typed_from_the_durable_connection_identity() {
        assert_eq!(super::connection_expiry("t3-connect-expiry:environment:123456"), Some(123456));
        assert_eq!(super::connection_expiry("t3-connect-expiry:unconnected"), None);
        assert_eq!(super::connection_expiry("t3-connect-401:environment:123456"), None);
        assert_eq!(super::connection_expiry("question:123456"), None);
        let notice = super::island_notice(&agent::actions::Notice {
            id: "t3-connect-expiry:environment:123456".into(),
            text: "Connect T3 · click".into(), kind: "info".into(), detail: None,
        });
        assert_eq!(notice.expires_ms, Some(123456));
        assert_eq!(notice.action, Some(ui::agent_notice::NoticeAction::ConnectT3));
        assert_eq!(notice.text, "Connect T3 · click");
    }
    #[test]
    fn only_real_worker_events_say_worker_update() {
        use super::delivery_label;
        for id in ["terminal:t:r:completed", "stuck:t:r:a", "question:t:q", "approval:t:idle"] {
            assert_eq!(delivery_label(id, "Worker t run r completed."), Some("Worker update"), "{id}");
        }
        assert_eq!(delivery_label("t3-connect-401:env", "Connect T3 · click"), Some("Connect T3 · click"));
        // Toby's own click on an `ask` card and a fast-read result are not worker updates.
        assert_eq!(delivery_label("ask-1b2c", "Question ask-1b2c: Toby clicked Yes. Question: Install?"), None);
        assert_eq!(delivery_label("fastread-9", "Fast read: read at 300 wpm."), None);
    }
    #[test]
    fn island_lines_carry_their_kind_and_every_detail_type() {
        use serde_json::json;
        use ui::agent_notice::{Detail, NoticeKind};
        let line = |kind: &str, detail: Option<serde_json::Value>| super::island_notice(&agent::actions::Notice { id: "n".into(), text: "Done".into(), kind: kind.into(), detail });
        assert_eq!(line("working", None).kind, NoticeKind::Working);
        assert_eq!(line("error", None).kind, NoticeKind::Error);
        assert!(line("looking", None).is_line());
        assert_eq!(line("info", Some(json!({"type":"text","text":"a"}))).detail, Some(Detail::Text("a".into())));
        assert_eq!(
            line("success", Some(json!({"type":"table","headers":["A","B"],"rows":[["1","2"],["3"]]}))).detail,
            Some(Detail::Table { headers: vec!["A".into(), "B".into()], rows: vec![vec!["1".into(), "2".into()], vec!["3".into()]] })
        );
        assert_eq!(line("info", Some(json!({"type":"svg","svg":"<svg/>"}))).detail, Some(Detail::Svg("<svg/>".into())));
        assert_eq!(line("looking", Some(json!({"type":"image","archive_id":"f1"}))).detail, Some(Detail::Image { archive_id: "f1".into() }));
    }
}
/// The island line for an outbox delivery to the agent. Only real T3 worker events say "Worker update"; a
/// question click or a fast-read result is Toby's own action and gets no line (the card or reader already closed).
fn delivery_label(id: &str, text: &str) -> Option<&'static str> {
    if text.starts_with("Connect T3") { return Some("Connect T3 · click"); }
    ["terminal:", "stuck:", "question:", "approval:"].iter().any(|k| id.starts_with(k)).then_some("Worker update")
}
struct Sink {
    workers: std::sync::OnceLock<std::sync::Weak<Workers>>,
    ui: ui::Ui,
    deliver: Delivery,
    reload: Reload,
    ask: Ask,
}
impl ActionSink for Sink {
    fn notice(&self, n: &Notice, p: &DeliveryPermit) -> Result<()> {
        // One update: the island draws a plain line (icon, words, pull-down detail); a Connect T3 notice takes the
        // card. The Agent window lists both.
        p.with(|| {
            let notice = island_notice(n);
            // Kept for pulling out of the notch before the session file records it.
            if let Some(d) = &notice.detail { crate::chat_history::shown_note(&notice.id, &notice.text, d); }
            let update = ui::UiUpdate::AgentNotice(notice);
            // ---- t3native: journal (shown: the agent's island line, whole) ----
            #[cfg(feature = "relay-only")]
            crate::diagnostics::journal_shown(&update);
            self.ui.send(update);
            Ok(())
        })
    }
    fn question(&self, q: &Question, p: &DeliveryPermit) -> Result<()> {
        (self.ask)(q, p)
    }
    fn question_closed(&self, id: &str, answer: &str, p: &DeliveryPermit) -> Result<()> {
        p.with(|| {
            self.ui.send(ui::UiUpdate::CloseQuestion { id: id.into(), answer: answer.into() });
            // Phone endpoint (remote.rs): closed by the agent, a click at the Mac or a tap on the phone.
            crate::remote::publish("ask_close", serde_json::json!({"request_id": id, "answer": answer}));
            Ok(())
        })
    }
    fn deliver(&self, id: &str, text: &str, p: &DeliveryPermit) -> Result<()> {
        // A failed send can leave the retry in the durable outbox while a late
        // receipt settles the original. Consume that row without waking the relay.
        if let Some(original) = id.strip_suffix(t3::told::REOFFER).filter(|s| s.starts_with("terminal:")) {
            let workers = self.workers.get().and_then(std::sync::Weak::upgrade)
                .context("Task receipt ledger unavailable during retry delivery")?;
            if !workers.told_send_retry(original, || (self.deliver)(id, text, p))? {
                return Ok(());
            }
        } else {
            (self.deliver)(id, text, p)?;
        }
        // Monitoring already has its durable island receipt. The outbox carries
        // only the agent delivery, so one outage has one presentation identity.
        if text.starts_with("Worker monitoring") { return Ok(()); }
        let Some(label) = delivery_label(id, text) else { return Ok(()) };
        self.notice(&Notice { id: id.into(), text: label.into(), kind: "info".into(), detail: None }, p)
    }
    fn reload(&self, id: &str, p: &DeliveryPermit) -> Result<()> {
        (self.reload)(id, p)
    }
}
/// The phone's T3 requests still running (`Host::t3_now`), by op.
#[cfg(feature = "phone")]
static IN_FLIGHT: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Marks `op` running; false when it already is.
#[cfg(feature = "phone")]
pub(crate) fn in_flight_begin(op: &str) -> bool {
    let mut f = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    if f.iter().any(|o| o == op) { return false; }
    f.push(op.to_owned());
    true
}
#[cfg(feature = "phone")]
pub(crate) fn in_flight_end(op: &str) {
    IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner()).retain(|o| o != op);
}

pub struct Host {
    pub actions: std::result::Result<Arc<Actions>, String>,
    pub workers: Mutex<Option<Arc<Workers>>>,
    /// The runtime the T3 client lives on, taken when it attaches: calls from outside it (the phone endpoint's
    /// threads, `t3_now`) run there.
    workers_rt: Mutex<Option<tokio::runtime::Handle>>,
    data: std::path::PathBuf,
    /// Bug notes (bugs.rs): the `bug_note` tool's inbox and island.
    pub bug_notes: crate::bugs::Filing,
    /// Scheduled wakes (`agent::wakes`, selfwake night 21 Oct): the schedule the wake tools, the heartbeat and
    /// `Heimdall --schedule-wake` share.
    pub wakes: std::result::Result<Arc<agent::wakes::Wakes>, String>,
    /// Quiet speaker naming: `name_voice` runs on the live pipeline, through its internal queue.
    pub voice_names: Mutex<Option<crossbeam_channel::Sender<crate::pipeline::Internal>>>,
    /// The menu's own action callback (main.rs `ui_action_callback`): the `settings` tool's changes go through it, as
    /// a click would.
    pub menu: Mutex<Option<MenuCallback>>,
    /// A lab run (a replay, the release gate's `--night-replay-smoke`; `Pipeline::new`'s `replay`): T3 stays off, so
    /// nothing reads the T3 pairing in the login Keychain, pairs, sweeps T3's threads or asks for its catalog (14 Nov:
    /// the gate's replay hung on that Keychain read while the Keychain was stuck).
    lab: std::sync::atomic::AtomicBool,
}
/// The menu's action callback, callable from the agent's thread.
pub type MenuCallback = Arc<dyn Fn(ui::UiAction) + Send + Sync>;
/// A speech receipt's store failed (a SQLite error: a held lock, a full disk): logged, and `None` so the line still
/// goes out. Anything else (Agent off, a replayed operation with other content) stays an error.
fn receipt_soft<T>(result: Result<T>, what: &str) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.downcast_ref::<rusqlite::Error>().is_some() => {
            eprintln!("Speech receipt {what} failed; the line goes out anyway: {e:#}");
            Ok(None)
        }
        Err(e) => Err(e),
    }
}
/// `Actions::set_state` on a receipt that exists, its store failures logged (`receipt_soft`).
fn set_state_soft(actions: &Actions, id: Option<&str>, state: &str, p: &DeliveryPermit) -> Result<()> {
    let Some(id) = id else { return Ok(()) };
    receipt_soft(actions.set_state(id, state, p), "update").map(drop)
}
impl Host {
    /// Runs `f` on the live pipeline through its internal queue (`name_voice`, `listen_to`): its answer, or None when
    /// none came within `seconds`.
    async fn on_pipeline(&self, p: &DeliveryPermit, seconds: u64, f: impl FnOnce(&mut crate::pipeline::Pipeline) -> Result<String> + Send + 'static) -> Result<Option<std::result::Result<String, String>>> {
        let tx = self.voice_names.lock().unwrap().clone().context("VOICES_UNAVAILABLE: Heimdall is not listening")?;
        let (reply, answer) = tokio::sync::oneshot::channel();
        p.with(|| {
            tx.send(crate::pipeline::Internal::Inference(Box::new(move |pipeline: &mut crate::pipeline::Pipeline| {
                let _ = reply.send(f(pipeline).map_err(|e| format!("{e:#}")));
                Ok(())
            })))
            .map_err(|_| anyhow::anyhow!("VOICES_UNAVAILABLE: the pipeline stopped"))
        })?;
        Ok(tokio::time::timeout(std::time::Duration::from_secs(seconds), answer).await.ok().and_then(Result::ok))
    }
    pub fn new(data: &Path) -> Self {
        Self {
            actions: Actions::open(&data.join("agent/mcp-actions.sqlite"))
                .map(Arc::new)
                .map_err(|_| "Action receipt store is unavailable; check free disk space".into()),
            workers: Mutex::new(None),
            workers_rt: Mutex::new(None),
            data: data.into(),
            bug_notes: Default::default(),
            wakes: agent::wakes::Wakes::open(&data.join("agent/wakes.sqlite"))
                .map(|w| {
                    // A delivered or cancelled wake settles the Scheduled item it made (bug note 2026-11-14T16-58-00).
                    w.on_settled(Arc::new(|id: &str, state: &str| {
                        let Some(host) = crate::islands::host() else { return crate::islands::wake_items::queue_early(id, state) };
                        if let Err(e) = crate::islands::wake_items::settle(&host.root, id, state) {
                            eprintln!("Scheduled item for wake {id}: {}", crate::islands::short_error(&e));
                        }
                    }));
                    Arc::new(w)
                })
                .map_err(|e| format!("WAKES_UNAVAILABLE: the wake schedule could not be opened ({e:#}); check free disk space")),
            voice_names: Mutex::new(None),
            menu: Mutex::new(None),
            lab: Default::default(),
        }
    }
    /// This process is a lab run: T3 off and its pairing never read (`lab`). Set before the agent first attaches.
    pub fn set_lab(&self) { self.lab.store(true, std::sync::atomic::Ordering::Release); }
    pub fn lab(&self) -> bool { self.lab.load(std::sync::atomic::Ordering::Acquire) }
    pub fn attach(
        &self,
        ui: ui::Ui,
        deliver: Delivery,
        reload: Reload,
        ask: Ask,
    ) -> Result<Arc<Workers>> {
        let actions = self
            .actions
            .as_ref()
            .map_err(|e| anyhow::anyhow!(e.clone()))?
            .clone();
        self.bug_notes.set_ui(ui);
        let sink = Arc::new(Sink {
            workers: std::sync::OnceLock::new(),
            ui,
            deliver,
            reload,
            ask,
        });
        actions.attach(sink.clone());
        if let Some(workers) = self.workers.lock().unwrap().clone() {
            let _ = sink.workers.set(Arc::downgrade(&workers));
            return Ok(workers);
        }
        let lab = self.lab();
        // A lab run's client never connects (no consent, no T3 CLI) and has no pairing to read.
        let client = if lab {
            Arc::new(Client::new(self.data.join("agent/no-t3-in-lab-runs.json"), Arc::new(NoPairing))?.with_consent(Default::default()))
        } else {
            #[cfg(not(test))]
            let client = Arc::new(Client::local(Arc::new(t3::Keychain))?.with_consent(crate::setup_wizard::t3_consent()).with_launch_record(self.data.clone()));
            #[cfg(test)]
            let client = Arc::new(Client::new(self.data.join("agent/fake-t3-runtime.json"), Arc::new(TestCredentials))?);
            client
        };
        let workers = Arc::new(Workers::open(
            &self.data.join("agent/t3-workers.sqlite"),
            client,
            actions,
        )?);
        let _ = sink.workers.set(Arc::downgrade(&workers));
        // The configured names, as in Heimdall's own prompt (unchanged for Heimdall and Toby; a rename applies to
        // tasks from the next Heimdall start).
        let names = agent::identity::current();
        // The general task rules, then this user's own from their private folder (`agent::environment::task_rules`).
        workers.set_brief_preamble(&agent::harness::task_preamble(&self.data, &names));
        workers.set_default_folder(&heimdall_home::home_dir());
        // Bug note 2026-12-15T02-53-07: a task result whose reply was silent, unplayed or cut goes back to the relay
        // once. Only where the relay's replies are attested by the input they answer (`Tools::with_reply_input`): Heimdall
        // T3's relay. Pi's coalesced notices name no single result, so there it stays off.
        workers.set_reoffers((crate::edition::RELAY_ONLY && !lab).then_some(t3::told::REOFFER_AFTER_MS));
        // Personal edition, real runs only: a settled task's claimed build output is cleaned when this user's private
        // config turns it on (`t3::workers::output_cleanup`); without that file it stays off.
        #[cfg(not(feature = "public"))]
        if !lab { t3::workers::output_cleanup::install(&workers, &self.data); }
        // ---- task account failover (bug note 2026-11-06T12-26-36) ----
        // A task failing on a Claude usage limit moves to the account with quota, read from the background jobs' quota
        // board (`background_fallback::quota_board`); `Settings::task_failover_off` turns it off. No board (the public
        // edition, tests): as off, nothing moves and the notice says nothing of it (night review H6, 6 Nov).
        let settings_file = self.data.join("settings.json");
        workers.set_accounts(Arc::new(move |wait| {
            if crate::settings::Settings::load(&settings_file).is_ok_and(|s| s.task_failover_off) {
                return Err(t3::workers::ACCOUNTS_OFF.into());
            }
            let board = crate::background_fallback::quota_board().ok_or(t3::workers::ACCOUNTS_OFF)?;
            let reading = if wait { board.fresh(std::time::Duration::from_secs(120), std::time::Duration::from_secs(20)) } else { board.snapshot(agent::now_ms()) };
            // Bug note 2026-11-08T02-03-49: with the limits Heimdall's own background calls met since that reading.
            reading.map(|r| crate::background_fallback::with_seen_limits(r, agent::now_ms())).ok_or_else(|| "the quota script gave no reading".to_owned())
        }));
        // ---- end task account failover ----
        // ---- crewmates (Toby, 14 Nov 17:09; t3::crew, docs/crew.md) ----
        // Permanent workers whose record lives in `<data>/agent/crew.sqlite`; a store that cannot open leaves T3 tasks
        // working and the crew tools answering CREW_UNAVAILABLE.
        if let Err(e) = t3::crew::Crew::open(&self.data.join("agent/crew.sqlite"), &workers) {
            eprintln!("crew: not attached: {e:#}");
        }
        // ---- end crewmates ----
        // Background Tasks ▸ Model on a T3 instance: each call is a thread through this client (background_t3.rs).
        // Not in a lab run: no T3 instance for background calls and no stale-thread sweep.
        #[cfg(not(test))]
        if !lab { crate::background_call::t3::set_client(workers.client.clone(), &self.data); }
        *self.workers.lock().unwrap() = Some(workers.clone());
        *self.workers_rt.lock().unwrap() = tokio::runtime::Handle::try_current().ok();
        // ---- t3native: journal (installed at the first attach, capture on its own thread; each attach hands it the new
        // T3 client; never in a lab run) ----
        #[cfg(all(feature = "relay-only", not(test)))]
        if !lab { crate::journal_t3n::attach(&self.data, workers.client.clone()); }
        // ---- end t3native ----
        Ok(workers)
    }
    /// A second session's T3 tools (Loki's, loki/app.rs) on the first one's T3 client: its own task ledger in its own
    /// folder and its own receipts, so what its tasks report goes through its own outbox (to its own sink), never to
    /// Heimdall's agent. `rules_data`: the data folder whose task rules go into the briefs (Toby's, shared). Built
    /// again at every start (re-review 24 Nov, item 4): each start of Heimdall's agent has its own T3 client and runtime,
    /// and a ledger kept from the first would call a client and runtime that are gone.
    #[cfg_attr(feature = "public", allow(dead_code))]
    pub fn attach_workers(&self, client: Arc<Client>, rules_data: &Path) -> Result<Arc<Workers>> {
        let actions = self.actions.as_ref().map_err(|e| anyhow::anyhow!(e.clone()))?.clone();
        let workers = Arc::new(Workers::open(&self.data.join("agent/t3-workers.sqlite"), client, actions)?);
        workers.set_brief_preamble(&agent::harness::task_preamble(rules_data, &agent::identity::current()));
        workers.set_default_folder(&heimdall_home::home_dir());
        *self.workers.lock().unwrap() = Some(workers.clone());
        *self.workers_rt.lock().unwrap() = tokio::runtime::Handle::try_current().ok();
        Ok(workers)
    }
    /// One of the agent's T3 tools (`task_cancel`, `t3_thread_send`) called from a plain thread: run on the T3
    /// client's runtime, waited for at most `wait`. `op` is the request's identity: T3 dedupes by it (its
    /// `clientRequestId`), and a call still running with it is not started again. Past `wait` the call goes on and
    /// this answers `remote::STILL_SENDING` (review 8 Nov: a timeout and the phone's retry sent twice).
    #[cfg(feature = "phone")]
    pub fn t3_now(&self, name: &str, args: Value, op: &str, p: &DeliveryPermit, wait: std::time::Duration) -> Result<String> {
        let workers = self.workers.lock().unwrap().clone().context("T3_UNAVAILABLE: T3 is not connected")?;
        let rt = self.workers_rt.lock().unwrap().clone().context("T3_UNAVAILABLE: T3 is not connected")?;
        // ---- t3native: journal (a send starts a run: capture reads the thread) ----
        #[cfg(feature = "relay-only")]
        if let Some(thread) = args["threadId"].as_str().filter(|_| name == "t3_thread_send") { heimdall_journal::hook::t3_sent(thread); }
        let (tx, rx) = std::sync::mpsc::channel();
        if !in_flight_begin(op) { return Ok(crate::remote::STILL_SENDING.into()); }
        let (name, op, p) = (name.to_owned(), op.to_owned(), p.clone());
        rt.spawn(async move {
            let result = workers.execute(&name, args, &op, &p).await;
            in_flight_end(&op);
            let _ = tx.send(result);
        });
        match rx.recv_timeout(wait) {
            Ok(result) => result,
            Err(_) => Ok(crate::remote::STILL_SENDING.into()),
        }
    }
    pub fn detach(&self) {
        if let Ok(actions) = &self.actions { actions.detach(); }
        self.workers.lock().unwrap().take();
    }
    /// A second session's server stopped (`attach_workers`): its T3 tools answer T3_UNAVAILABLE until the next start.
    #[cfg_attr(feature = "public", allow(dead_code))]
    pub fn detach_workers(&self) {
        self.workers.lock().unwrap().take();
        self.workers_rt.lock().unwrap().take();
    }
    /// The agent's runtime is running: T3 calls made from plain threads (persona threads, the phone's `t3_now`) run on
    /// it. `attach` runs before that runtime exists, so the handle it records there is empty (install check 30 Nov 18:14).
    pub(crate) fn runtime_started(&self, rt: tokio::runtime::Handle) {
        *self.workers_rt.lock().unwrap() = Some(rt);
    }
    // ---- night1130 persona-threads: a persona's T3 thread on the agent's own T3 client ----
    /// The agent's T3 client and the runtime it runs on, once its T3 workers attached (`persona::thread::LazyT3`).
    pub(crate) fn t3_client(&self) -> Option<(Arc<Client>, tokio::runtime::Handle)> {
        let client = self.workers.lock().unwrap().as_ref().map(|w| w.client.clone())?;
        Some((client, self.workers_rt.lock().unwrap().clone()?))
    }
    // ---- end night1130 persona-threads ----
    /// The `speak` tool: said at once, and remembered for this turn so the final reply never says it again
    /// (`agent::reply`).
    pub fn speak(
        &self,
        tools: &crate::bridge::Tools,
        text: &str,
        language: &str,
        op: &str,
        p: &DeliveryPermit,
    ) -> Result<String> {
        self.say_as(tools, text, language, op, p, true, None)
    }
    /// The `speak` tool with its `now` (night 1115, Toby 14 Nov 19:04: "you decide when"): on a call the line is said
    /// as soon as he pauses, over the others, and a turn he did not start may speak in the call.
    pub fn speak_now(
        &self,
        tools: &crate::bridge::Tools,
        text: &str,
        language: &str,
        op: &str,
        p: &DeliveryPermit,
        now: bool,
    ) -> Result<String> {
        crate::bridge::speech_policy::NEXT_URGENT.with(|n| n.set(now));
        let result = self.say_as(tools, text, language, op, p, true, None);
        // Taken by `Tools::speak` when the line was queued; never left for the next line on this thread.
        crate::bridge::speech_policy::NEXT_URGENT.with(|n| n.set(false));
        result
    }
    /// What `say` answers when the words went out as text on the island instead of Heimdall's voice (Speaking off,
    /// speech held or failed): Toby has to read them (`bridge::unread`).
    pub const SHOWN_ON_ISLAND: &'static str = "Shown on the island.";
    /// What `say` answers when the words wait for the arrival settle (bridge/speech_policy.rs `ARRIVAL_SETTLE`).
    pub const HELD_FOR_ARRIVAL: &'static str = "Held for after the arrival settle.";
    /// The path every reply takes to Toby, a `speak` call or a turn's final reply (`Tools::agent_final_answer`):
    /// Heimdall's voice with Speaking on, an island line with it off or when speech cannot start. Once per `op`.
    pub fn say(
        &self,
        tools: &crate::bridge::Tools,
        text: &str,
        language: &str,
        op: &str,
        p: &DeliveryPermit,
    ) -> Result<String> {
        self.say_as(tools, text, language, op, p, false, None)
    }
    fn say_as(
        &self,
        tools: &crate::bridge::Tools,
        text: &str,
        language: &str,
        op: &str,
        p: &DeliveryPermit,
        tool_call: bool,
        // A held line said now: when it was held (host clock), whether Toby's words reached the agent after it, so it
        // is said even in a call (he is talking to Heimdall), and whether it was held for his silence (`quiet`).
        held: Option<(u64, bool, bool)>,
    ) -> Result<String> {
        let text = agent::reply::visible_text(text);
        anyhow::ensure!(!text.trim().is_empty(), "No visible speech");
        let actions = self
            .actions
            .as_ref()
            .map_err(|e| anyhow::anyhow!(e.clone()))?;
        // The receipt makes a replayed call say nothing twice. A receipt store that fails (SQLite: a held lock, a full
        // disk) never costs Toby the reply: logged, and the line goes out without it (1 Nov 00:17-00:21, three replies
        // lost to "database is locked").
        let id = receipt_soft(actions.receipt(
            op,
            "speech",
            &serde_json::to_string(&(text, language))?,
            None,
            p,
        ), "write")?;
        let state = match &id {
            Some(id) => receipt_soft(actions.state(id), "read")?.unwrap_or_else(|| "pending".into()),
            None => "pending".into(),
        };
        let id = id.as_deref();
        // Loki's line (loki/host.rs): owned by Loki from here to the speaker.
        let loki = is_loki_op(op);
        if state == "pending" {
            if tool_call { tools.replies.lock().unwrap().said(text); }
            // One tool in both modes ("completely agnostic to whether the sound is on or off"):
            // Speaking on is Heimdall's voice; off, or speech that cannot start, is the text as an island line.
            // Speaking off keeps replies text-only on both the Mac and the phone (bug note 2026-12-16T11-51-00:
            // Toby, 16 Dec: "it shouldn't speak if speaking is off").
            // ---- night1130 speech-gate: whether the main voice says it is the speech gate's decision (bridge/speech_gate.rs
            // `main_voice`, bug note 2026-11-30T10-26-47); this carries it out. Speaking off, or another Heimdall
            // listening, or Loki without a phone mode: shown on the island. While Speaking is on and the phone owns
            // the output: said on the phone, before the Mac's own holds (7 Nov). Toby pressed Stop on this run: the rest of it shows unsaid
            // (review 5 Nov). A notice run's line right after he got home waits for the arrival settle (night 1116). Calls
            // hold nothing (night 1127): every line is spoken now, by the same rules as outside a call; only Toby's own
            // voice turns it into text (`hold`). ----
            let urgent = crate::bridge::speech_policy::NEXT_URGENT.with(|n| n.get());
            let line = crate::bridge::speech_gate::Line::for_op(op, held.is_some(), is_persona_op(op), loki);
            // Bug note 2026-12-15T02-53-07: the task result this line is the reply to (`Provenance::answers`), if any. A
            // held line said now was on its way since it was held (`counted`): its end is that hold's end.
            let answers = crate::bridge::speech_policy::Provenance::current().answers;
            // A line Loki held for Heimdall's return was counted when held (`Tools::with_line_out`).
            let counted = held.is_some() || crate::bridge::Tools::line_out_now();
            let now_ns = capture::host_now_ns();
            // His voice since the arrival ends the settle: read it now (it is otherwise read only while lines wait).
            if let Some(ago) = tools.toby.spoke_ago() { tools.speech_policy.toby_spoke(now_ns.saturating_sub(ago.as_nanos() as u64)); }
            let arrival = || {
                (!urgent && tools.speech_policy.notice_run()).then(|| tools.speech_policy.arrival_settling(now_ns)).flatten()
            };
            let speaking_on = tools.enabled.load(std::sync::atomic::Ordering::Acquire);
            let other_heimdall = crate::edition::COEXIST && t3::quiet::on();
            let facts = crate::bridge::speech_gate::MainFacts {
                speaking_on,
                phone: false,
                other_heimdall,
                line,
                run_stopped: tools.speech_policy.run_stopped(),
                arrival: &arrival,
            };
            let verdict = crate::bridge::speech_gate::main_voice(&facts);
            // Queued lines are journalled when they end. Record the others here.
            if let crate::bridge::speech_gate::MainVoice::Shown(reason) = verdict { tools.gate_line(line, "shown", Some(reason), text, op, counted); }
            match verdict {
                crate::bridge::speech_gate::MainVoice::Shown("speaking_off") | crate::bridge::speech_gate::MainVoice::Shown("loki_not_on_the_phone") => {
                    return Self::island_line(tools, actions, id, text, op, p);
                }
                // ---- t3native ---- while the installed Heimdall listens, Heimdall T3 says nothing aloud: one voice. The
                // line is shown on the island, and a `speak` call is told why (integration review 21 Nov, F07).
                crate::bridge::speech_gate::MainVoice::Shown("another_heimdall_listening") => {
                    tools.record_diagnostic("speech_held", serde_json::json!({"event":"another Heimdall is listening, shown on the island","op":op}));
                    Self::island_line(tools, actions, id, text, op, p)?;
                    return Ok(if tool_call { QUIET_FOR_OTHER.into() } else { Self::SHOWN_ON_ISLAND.into() });
                }
                crate::bridge::speech_gate::MainVoice::Phone => {
                    return Self::island_line(tools, actions, id, text, op, p);
                }
                crate::bridge::speech_gate::MainVoice::Shown(_) => {
                    tools.record_diagnostic("speech_held", serde_json::json!({"event":"the user pressed Stop on this run, shown on the island","op":op}));
                    Self::island_line(tools, actions, id, text, op, p)?;
                    return Ok(if tool_call { stopped_run() } else { Self::SHOWN_ON_ISLAND.into() });
                }
                crate::bridge::speech_gate::MainVoice::Arrival(wait) => {
                    tools.record_diagnostic("speech_held", serde_json::json!({"event":"just arrived home, said after the settle or when the user speaks","op":op,"wait_s":wait.as_secs()}));
                    eprintln!("speech: a notice run's line waits for the arrival settle ({} s, or until the user speaks)", wait.as_secs());
                    tools.speech_policy.hold_arrival(text, language, now_ns, p);
                    // Bug note 2026-12-15T02-53-07: held, a result's reply is on its way; its replay or its drop ends it.
                    if let (Some(a), false) = (&answers, counted) { tools.answer_out(a); }
                    set_state_soft(actions, id, "shown", p)?;
                    return Ok(if tool_call { crate::bridge::speech_policy::held_for_arrival(wait.as_secs()) } else { Self::HELD_FOR_ARRIVAL.into() });
                }
                crate::bridge::speech_gate::MainVoice::Queue => {}
            }
            // The agent's run reply (a `speak` call or its final reply), not app lines (quota, emergency mode), a held
            // line said later, a persona's or Loki's line.
            let run_reply = matches!(line, crate::bridge::speech_gate::Line::Reply | crate::bridge::speech_gate::Line::Final);
            // ---- end night1130 speech-gate ----
            set_state_soft(actions, id, "submitting", p)?;
            // Written to be read as well as heard: list items and short lines become sentences for the voice.
            // ---- quiet hold (lane S, night 1113): a notice run's line (or a replayed quiet-held one) is recorded under
            // the queue's lock (`Tools::speak`), and waits for Toby's silence if he is talking when it would play ----
            let notice = match held {
                Some((at, _, true)) => Some(Some(at)),
                None if run_reply && tools.speech_policy.notice_run() => Some(None),
                _ => None,
            };
            crate::bridge::speech_policy::NEXT_NOTICE.with(|n| n.set(notice));
            // Bug note 2026-11-17T17-30-45: links, source lists and paths are never said; a `speak` line shows them on
            // the island instead (the final reply is shown whole already).
            if tool_call { show_left_out(actions, text, op, p); }
            let queued = agent::mcp::ToolHost::speak(tools, &agent::reply::for_speech(text), language, p);
            crate::bridge::speech_policy::NEXT_PIN.with(|n| n.borrow_mut().take());
            crate::bridge::speech_policy::NEXT_NOTICE.with(|n| n.set(None));
            // ---- end quiet hold ----
            match queued {
                Ok(job) => {
                    tools.speech_gate.queued(job, line, op, text); // night1130 speech-gate: journalled as it ends
                    // Bug note 2026-12-15T02-53-07: a result's reply on its way; its end decides (`Tools::answer_end`).
                    if let (Some(a), false) = (&answers, counted) { tools.answer_out(a); }
                    // A newer reply goes out: lines held in a call before it are not said after it. A held line said now
                    // supersedes only those held before it, never one held since (review: the answer to his words).
                    tools.speech_policy.reply_queued(held.map_or_else(capture::host_now_ns, |(at, _, _)| at));
                    if run_reply { tools.run_speech(job); }
                    if is_persona_op(op) { tools.persona_speech(job, persona_speaker(op)); }
                    if loki { tools.loki_speech(job); }
                    set_state_soft(actions, id, &format!("queued:{job}"), p)?;
                    // The words show on the island as each sentence starts playing (`UiUpdate::SpokenText`, from
                    // playback; "I want the text to also appear on the Dynamic Island").
                    return Ok(format!("Speech queued: {}.", id.unwrap_or("unrecorded")));
                }
                Err(e) => {
                    set_state_soft(actions, id, "failed", p)?;
                    eprintln!("Speech failed, shown on the island instead: {e:#}");
                    tools.gate_line(line, "failed", Some("queue_failed"), text, op, counted); // night1130 speech-gate
                    return Self::island_line(tools, actions, id, text, op, p);
                }
            }
        }
        let id = id.unwrap_or_default();
        if state.starts_with("queued:") {
            return Ok(format!("Speech queued: {id}."));
        }
        if state == "shown" {
            return Ok(Self::SHOWN_ON_ISLAND.into());
        }
        anyhow::bail!(
            "SPEECH_UNCONFIRMED: receipt {id} is {state}; do not automatically repeat speech"
        )
    }
    /// Lines held while Toby was in a conversation are said once it is over, and the newest at once when his words
    /// reached the agent after it (bridge/speech_policy.rs): checked from `Tools::speech_status` on every capture event,
    /// so the common case is one lock. Each line goes through the normal speech path with no lead-in, once; stale and
    /// superseded lines are dropped by the policy.
    pub(crate) fn replay_held(&self, tools: &crate::bridge::Tools) {
        let policy = &tools.speech_policy;
        // Bug note 2026-12-15T02-53-07: results' replies the phone ended, or held lines dropped, since the last event.
        tools.settle_answer_lines();
        if !policy.has_held() && !policy.has_unshown() {
            return;
        }
        let now = capture::host_now_ns();
        // Arrival settle: his own speech since an arrival-held line was held makes it due (once he is quiet).
        if let Some(ago) = tools.toby.spoke_ago() { policy.toby_spoke(now.saturating_sub(ago.as_nanos() as u64)); }
        let may_speak = tools.enabled.load(std::sync::atomic::Ordering::Acquire) && !tools.toby.holds() && !tools.heimdall_speaking();
        let permit = may_speak.then(|| tools.agent_enabled.permit().ok()).flatten();
        // A quiet-held line waits while a skipped reply's latch is up (quiet hold, lane S): it would be skipped again.
        let due = policy.due_held_with(now, permit.is_some(), !tools.toby.skipping(), tools.toby.awaiting_final());
        tools.settle_answer_lines(); // the held lines it dropped
        // ---- quiet hold (lane S, night 1113): the agent learns which notice lines stayed text ----
        let unsaid = policy.take_unsaid();
        if !unsaid.is_empty() { let _ = tools.context_note("unheard-speech:quiet-stale", crate::bridge::speech_policy::quiet_dropped_note(&unsaid)); }
        // Arrival-held lines dropped unsaid were never shown: shown now and the agent told (review n16). They wait while
        // the agent is off (neither the island line nor the note could go out).
        if tools.agent_enabled.permit().is_ok() {
            let unshown = policy.take_unshown();
            if !unshown.is_empty() {
                let _ = tools.context_note("unheard-speech:arrival-dropped", crate::bridge::speech_policy::arrival_dropped_note(&unshown));
                for text in &unshown { tools.unheard_line(text); }
            }
        }
        // ---- end quiet hold ----
        for crate::bridge::speech_policy::Due { line, addressed } in due {
            // Said in the epoch it was held in (`due_held` dropped it if Agent or Heimdall was off since).
            let p = &line.permit;
            let what = if addressed { "said: the user spoke to Heimdall after it" } else if line.arrival { "said after the arrival settle" } else if line.quiet { "said once the user was quiet" } else { "replayed after the call" };
            crate::bridge::speech_policy::held_log(what, now.saturating_sub(line.held_ns));
            let op = format!("held-replay:{}", uuid::Uuid::new_v4());
            // ---- dup1214 ---- said under what it voices (the relay's message, a `speak` call), as it would have been at
            // once: one chat row, not a second. None kept: a line of its own, whatever is in scope here.
            let said = line.provenance.scope(|| crate::remote::with_speech_turn(line.turn.clone(), || self.say_as(tools, &line.text, &line.language, &op, p, false, Some((line.held_ns, addressed, line.quiet)))));
            match said {
                Ok(said) if said.starts_with("Speech queued") => {}
                Ok(said) => eprintln!("speech: held line not replayed: {said}"),
                Err(e) => eprintln!("speech: held line not replayed: {e:#}"),
            }
        }
    }
    /// The text of a `speak` call as an island line. It is said at this moment, so it enters the decider's
    /// conversation as a Heimdall turn; only real playback opens the 30-second reply window.
    fn island_line(
        tools: &crate::bridge::Tools,
        actions: &Actions,
        id: Option<&str>,
        text: &str,
        op: &str,
        p: &DeliveryPermit,
    ) -> Result<String> {
        // Drama 3's delivery tags (21 Nov) are for the voice alone: the island reads the line without them.
        let text = &speak::drama3::without_delivery_tags(text);
        actions.notice(&format!("{op}:island-line"), text, "info", None, p)?;
        set_state_soft(actions, id, "shown", p)?;
        // Loki's line shown as text is his: never a Heimdall turn in the decider's conversation.
        if !is_loki_op(op) { tools.island_line_said_as(persona_speaker(op).as_deref().unwrap_or("Heimdall"), &agent::reply::for_speech(text), capture::host_now_ns()); }
        Ok(Self::SHOWN_ON_ISLAND.into())
    }
    /// The `computer` tool: Accessibility, or the work screen with its picture (heimdall_computer::workscreen).
    /// Presses and the work screen wait for Control Apps; typing does not (bug note 2026-11-12T14-04-13). A replay of the same call answers what the first did and acts nothing twice.
    pub async fn computer(&self, tools: &crate::bridge::Tools, args: Value, op: &str, p: &DeliveryPermit) -> Result<(String, Option<Vec<u8>>)> {
        let actions = self.actions.as_ref().map_err(|e| anyhow::anyhow!(e.clone()))?;
        // Review C5 (night 10-11 Nov): the receipt keeps a digest of typed or set text, never the text, and no answer
        // (a read-back holds window and field text); a replay says it ran and acts nothing twice.
        let receipt = actions.receipt(op, "computer", &computer_receipt_body(&args), None, p)?;
        if let Some(line) = actions.state(&receipt)?.strip_prefix("done:") {
            return Ok((line.to_owned(), None));
        }
        p.check()?;
        // Review C3, C4: the owner's recent lines for `owner_asked`, and Seeing as the menu holds it.
        let owner_lines = tools.recent_user_lines();
        let consent = heimdall_computer::workscreen::Consent::live(tools.screen_off.clone());
        let action = args["action"].as_str().unwrap_or("call").to_owned();
        let repeatable = computer_repeatable(&action);
        if !repeatable && !actions.begin_once(&receipt, p)? {
            anyhow::bail!("OUTCOME_UNKNOWN: this operation was already attempted. Inspect the result. Do not retry.");
        }
        let answer = tokio::task::spawn_blocking(move || heimdall_computer::run_with_consent(&args, &owner_lines, consent))
            .await
            .map_err(|e| anyhow::anyhow!("OUTCOME_UNKNOWN: the Accessibility call stopped ({e}). Check the result. Do not retry."))?;
        // {user} and the like become the owner's names (identity tokens), as every computer answer does.
        let names = agent::identity::current();
        let answer = answer.map_err(|e| anyhow::anyhow!("{}", agent::identity::tokens(&format!("{e:#}"), &names)))?;
        let text = agent::identity::tokens(&answer.text, &names);
        let state = if repeatable { "read".to_owned() } else { format!("done:{}", computer_replay_line(&action)) };
        actions.set_state(&receipt, &state, p)?;
        Ok((text, answer.image))
    }

    pub async fn action(
        &self,
        tools: &crate::bridge::Tools,
        name: &str,
        args: Value,
        op: &str,
        p: &DeliveryPermit,
    ) -> Result<String> {
        let actions = self
            .actions
            .as_ref()
            .map_err(|e| anyhow::anyhow!(e.clone()))?;
        match name {
            "island_notice" => {
                let id = actions.notice_with(
                    op,
                    args["text"].as_str().unwrap(),
                    // No agent status kinds since 19 Oct: the agent's notices are content.
                    "info",
                    args["notice_id"].as_str(),
                    args.get("detail"),
                    p
                )?;
                // ---- phone endpoint (remote.rs): the agent's args as shown, with the id the island uses ----
                let mut shown = args.clone();
                if shown["notice_id"].as_str().is_none() { shown["notice_id"] = id.clone().into(); }
                // Pixels only for a phone that listens (notices are not kept for a later client).
                let shown = if crate::remote::HUB.listeners() > 0 { crate::remote::with_image_data(shown, ui::load_attachment) } else { shown };
                crate::remote::publish("island_notice", shown);
                Ok(format!("Notice shown: {id}."))
            }
            "ask_close" => {
                let id = args["request_id"].as_str().unwrap();
                let closed = actions.close_question(id, args["answer"].as_str().unwrap(), p)?;
                // Closed, clicked or gone: it no longer takes Toby's words (bridge/questions.rs).
                tools.question_settled(id);
                Ok(match closed.as_str() {
                    "closed" => "Question closed.".to_string(),
                    // The ledger says "by click" for every commit, a spoken choice's too (R12): the reply names no source.
                    "already answered by click" => "Question already answered; nothing to close.".to_string(),
                    other => format!("Question {other}; nothing to close."),
                })
            }
            "ask" => {
                // One card for one or more questions (24 Oct): the legacy `question` + `options` is one of them.
                let items = agent::actions::parse_ask(&args)?;
                let id = actions.ask(op, &items, p)?;
                // ---- phone endpoint (remote.rs): the agent's args as shown, with the card's request_id ----
                let mut shown = args.clone();
                shown["request_id"] = id.clone().into();
                crate::remote::publish("ask", shown);
                // speech-policy (night 3): a card is never read aloud, in any mode ("the text to speech
                // by default reads those typed questions, which is kind of annoying"; bridge/speech_policy.rs).
                // The decider judges a spoken answer ("yeah go ahead") against the question, in both modes; the
                // question card is the visible form, so it is not repeated as an island line.
                // Once per call: a replayed call finds its context receipt already done.
                let asked = items.iter().map(|i| i.question.as_str()).collect::<Vec<_>>().join(" ");
                let context = actions.receipt(&format!("{op}:question-context"), "context", &asked, None, p)?;
                if actions.state(&context)? == "pending" {
                    tools.replies.lock().unwrap().said(&asked);
                    tools.question_asked(&asked, None, capture::host_now_ns());
                    actions.set_state(&context, "done", p)?;
                }
                Ok(format!(
                    "Question pending: request_id {id}. Their click arrives at once; when they talk to you instead, the card stays open, and you call ask_close once their words answer it."
                ))
            }
            // ---- night1206 secret ---- Heimdall's own secret card (secret_ask.rs, bug note 2026-12-06T23-47-01).
            "ask_secret" => crate::secret_ask::start(tools, actions, &args, op, p),
            // ---- end ----
            "fast_read" => crate::fast_read::start(tools, actions, &args, op, p),
            // Pointing and drawing mode (drawing.rs).
            "point" => crate::drawing::point(tools, &args, p),
            "drawing_mode" => crate::drawing::drawing_mode(tools, &args, p),
            // Bug notes (bugs.rs): Heimdall's own plain-English note for the night fixing round. Personal edition only:
            // the public contract has no `bug_note` (docs/personal/bugs.md).
            #[cfg(not(feature = "public"))]
            "bug_note" => self.bug_notes.file(actions, &args, op, p),
            // Scheduled wakes (agent::wakes): replayed by the call's operation id; the heartbeat delivers them.
            "schedule_wake" | "list_wakes" | "cancel_wake" => {
                let wakes = self.wakes.as_ref().map_err(|e| anyhow::anyhow!(e.clone()))?;
                // ---- wakes for the user's requests (bug note 2026-11-14T16-58-00): islands/wake_items.rs ----
                if let Some(host) = crate::islands::host() {
                    if let Err(e) = crate::islands::wake_items::reconcile(&host.root, |id| wakes.state(id)) {
                        eprintln!("Scheduled items for wakes: {}", crate::islands::short_error(&e));
                    }
                }
                if name == "schedule_wake" {
                    if let Some(asked) = args["user_asked"].as_str().map(str::trim).filter(|q| !q.is_empty()) {
                        let (wake, line) = p.with(|| agent::wakes::schedule_tool(wakes, &args, op))?;
                        if wake.state != "pending" { return Ok(line) }
                        let title = crate::islands::wake_items::title(args["item"].as_str(), &wake.message);
                        let added = crate::islands::host()
                            .context("ISLANDS_UNAVAILABLE: Floating Islands are not running, so it is not in their Scheduled list")
                            .and_then(|h| p.with(|| crate::islands::wake_items::add(&h.root, &wake.id, (wake.due_ms / 1000) as i64, &title, asked, crate::islands::tools::now_s() as i64)));
                        return Ok(match added {
                            Ok(shown) => format!("{line} {shown}"),
                            Err(e) => format!("{line} {}", crate::islands::short_error(&e)),
                        });
                    }
                }
                // ---- end wakes for the user's requests ----
                p.with(|| agent::wakes::tool(wakes, name, &args, op))
            }
            // Archive clips (mcp_clip.rs): a window of the archive as a movie, read-only.
            "archive_clip" => crate::mcp_clip::clip(tools, args, p).await,
            // Taste ledger (agent::taste): one judgement per call, once per operation; search reads the file.
            "taste_note" => {
                // A replayed call answers what the first did (the entry's id, which `follows` needs); a crash between
                // the append and the receipt is caught by the ledger's own repeat check.
                let receipt = actions.receipt(op, "taste_note", &args.to_string(), None, p)?;
                if let Some(line) = actions.state(&receipt)?.strip_prefix("saved:") {
                    return Ok(line.to_owned());
                }
                let ledger = agent::taste::path(&self.data);
                let archive = agent::taste::archive_path(&self.data);
                let line = p.with(|| agent::taste::note(&ledger, &args, Some(&archive)))?;
                actions.set_state(&receipt, &format!("saved:{line}"), p)?;
                Ok(line)
            }
            "taste_search" => {
                let search = |ledger: &Path| agent::taste::search_answer(
                    ledger,
                    args["query"].as_str(),
                    args["verdict"].as_str(),
                    args["since"].as_str(),
                    args["limit"].as_u64().map_or(agent::taste::SEARCH_DEFAULT, |n| n as usize),
                );
                // Heimdall's, Loki's or both ledgers (`scope`, default this session's own: loki/archive.rs).
                #[cfg(not(feature = "public"))]
                return crate::loki::archive::taste_search(&self.data, args["scope"].as_str(), search);
                #[cfg(feature = "public")]
                return search(&agent::taste::path(&self.data));
            }
            // Plan Refresher LLM retired (23 Dec 2026 audit): Schedule is driven deterministically from wakes + plan_edit.
            "refresh_plan" => {
                if let Some(h) = crate::islands::host() {
                    let _ = crate::islands::wake_items::refresh(&h.root);
                }
                Ok("Schedule synced directly from wakes and reminders (Plan Refresher LLM retired).".into())
            }
            // Quiet speaker naming (pipeline/voice_names.rs): renames on the live pipeline, past lines included.
            "name_voice" => {
                let (voice, name) = (args["voice"].as_str().unwrap().to_owned(), args["name"].as_str().unwrap().to_owned());
                // An archive-wide relabel of a long-heard voice can take a while on the pipeline thread.
                // Joining a voice to a listened guest would listen to it too: only in a run Toby woke (listen_to.rs).
                // voice "latest": the unnamed voice that spoke last in Toby's last conversation ("I was just talking
                // to Elizabeth"), in one step; the reply says what they said and who else was unnamed there.
                let latest = crate::pipeline::LATEST_VOICE.iter().any(|w| voice.trim().eq_ignore_ascii_case(w));
                match self.on_pipeline(p, 90, move |pipeline| {
                    if !latest {
                        pipeline.agent_may_name(&voice, &name)?;
                        return pipeline.rename_voice(&voice, &name);
                    }
                    let (code, quote, others) = pipeline.latest_unnamed_voice()?;
                    pipeline.agent_may_name(&code, &name)?;
                    let line = pipeline.rename_voice(&code, &name)?;
                    let said = if quote.is_empty() { String::new() } else { format!(" They last said \u{201c}{quote}\u{201d}.") };
                    let rest = if others.is_empty() { String::new() } else { format!(" Also unnamed in that conversation: {}.", others.join(", ")) };
                    Ok(format!("{line}{said}{rest}"))
                }).await? {
                    Some(Ok(line)) => Ok(line),
                    Some(Err(e)) => anyhow::bail!("NOT_NAMED: {e}"),
                    None => anyhow::bail!("VOICES_UNAVAILABLE: no answer from the pipeline yet; check timeline_search before trying again"),
                }
            }
            // Listening to guests (pipeline/listen_to.rs): only in a run Toby's own words woke.
            "recognition_word" => p.with(|| tools.speech_policy.recognition_word(
                &self.data, args["action"].as_str().unwrap(), args["word"].as_str().unwrap(), capture::host_now_ns(),
            )),
            "listen_to" => {
                let (speaker, on) = (args["speaker"].as_str().unwrap().to_owned(), args["on"].as_bool().unwrap());
                // ---- night1203 persona-listen ---- (bug note 2026-12-02T14-16-47) a name he said that the transcript
                // spelled otherwise ("Fosta" for Foster) is matched against the call's speakers (none known: exact).
                let speakers: Vec<String> = if on {
                    match self.on_pipeline(p, 10, |pipeline| Ok(pipeline.call_speakers().join("\n"))).await? {
                        Some(Ok(names)) => names.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect(),
                        _ => vec![],
                    }
                } else { vec![] };
                tools.speech_policy.listen_change_among(on.then_some(speaker.as_str()), &speakers, capture::host_now_ns()).map_err(|e| anyhow::anyhow!(e))?;
                // ---- end night1203 persona-listen ----
                match self.on_pipeline(p, 10, move |pipeline| pipeline.set_listening(&speaker, on, "agent")).await? {
                    Some(Ok(line)) => Ok(line),
                    Some(Err(e)) => anyhow::bail!("NOT_CHANGED: {e}"),
                    None => anyhow::bail!("VOICES_UNAVAILABLE: no answer from the pipeline yet; try once more"),
                }
            }
            // ---- Camera and gaze (personal edition, night 1120; gaze_tools.rs): where Toby looked. Reads only. ----
            #[cfg(all(feature = "camera", not(feature = "public")))]
            "gaze" => {
                let session = tools.archive_session.lock().unwrap().clone().context("ARCHIVE_UNAVAILABLE: the archive is not attached")?;
                let root = crate::archive::store_root(&session);
                let status = crate::camera::last_status().map(|s| crate::gaze_tools::gaze_status::line(&s));
                p.check()?;
                tokio::task::spawn_blocking(move || crate::gaze_tools::tool(&root, &args, status, &crate::gaze_tools::displays()))
                    .await
                    .map_err(|e| anyhow::anyhow!("GAZE_UNAVAILABLE: {e}"))?
            }
            // A report or image on the phone's viewer (remote_reports.rs). Personal edition only, as the endpoint.
            #[cfg(not(feature = "public"))]
            "phone_show" => p.with(|| crate::remote_reports::show(&args)),
            // Panels and what the devices can do (13 Dec, contract panels/1; panels.rs, capabilities.rs).
            "panel" => { p.check()?; tokio::task::spawn_blocking(move || crate::panels::live::tool(&args)).await.map_err(|e| anyhow::anyhow!("PANEL_FAILED: {e}"))? }
            "capabilities" => p.with(|| Ok(crate::capabilities::tool(&args))),
            // Persona agents (23 Nov, personal edition; persona/mod.rs): Toby talks with a persona's own session.
            #[cfg(not(feature = "public"))]
            "persona_start" => {
                p.check()?;
                let data = self.data.clone(); // night1130 persona-scenario: this Heimdall's conductor
                tokio::task::spawn_blocking(move || crate::persona::tool_start(&data, &args)).await.map_err(|e| anyhow::anyhow!("PERSONA_FAILED: {e}"))?
            }
            #[cfg(not(feature = "public"))]
            "persona_end" => {
                p.check()?;
                let data = self.data.clone();
                tokio::task::spawn_blocking(move || crate::persona::tool_end(&data)).await.map_err(|e| anyhow::anyhow!("PERSONA_FAILED: {e}"))?
            }
            // ---- night1128 persona-messaging (bug note 2026-11-28T05-40-49): a message to a persona's own session ----
            #[cfg(not(feature = "public"))]
            "persona_message" => {
                p.check()?;
                let data = self.data.clone();
                tokio::task::spawn_blocking(move || crate::persona::messaging::tool_message(&data, &args)).await.map_err(|e| anyhow::anyhow!("PERSONA_FAILED: {e}"))?
            }
            // ---- end night1128 persona-messaging ----
            // Acting in another app through Accessibility (heimdall_computer, bug note 2026-10-22T19-16-01). Off until
            // Toby turns on Control Apps. A replay of the same call answers what the first did and acts nothing twice.
            "computer" => self.computer(tools, args, op, p).await.map(|(text, _)| text),
            // Text at the caret (Toby, 16 Nov 12:47: "next time I want you to be allowed to do that"; 18 Nov 17:44:
            // "when I say you write it, just write it"): no words of his needed; nothing targeted, never Return. The focused field is checked before and read back
            // after (17 Nov): WRITTEN only when seen there. A replay pastes nothing twice.
            "write_at_caret" => {
                let receipt = actions.receipt(op, "write_at_caret", &computer_receipt_body(&args), None, p)?;
                if let Some(line) = actions.state(&receipt)?.strip_prefix("done:") {
                    return Ok(line.to_owned());
                }
                p.check()?;
                let text = write_at_caret_allowed(&args, &tools.recent_user_lines())?;
                let send = write_at_caret_send(&args, &tools.recent_user_lines())?;
                let line = computer_named(tokio::task::spawn_blocking(move || crate::pipeline::write_command::paste(&text, send))
                    .await
                    .map_err(|e| anyhow::anyhow!("NOT_WRITTEN: the paste stopped ({e})"))?)?;
                let line = sent_line(send, line);
                // What the first call found (written, or pasted and not confirmed), never "at the caret" blindly.
                actions.set_state(&receipt, &format!("done:This same write_at_caret call already ran ({line}); do not paste it again."), p)?;
                Ok(line)
            }
            // Forgetting a window of the archive (forget.rs; 17 Nov: footage deleted without anyone looking at it): a dry
            // run counts; a forget only with the owner's own words asking for it. Counts only. A replay answers what
            // the first call did and forgets nothing twice; the receipt keeps the window, never the words.
            "forget_range" => {
                let session = tools.archive_session.lock().unwrap().clone().context("ARCHIVE_UNAVAILABLE: the archive is not attached")?;
                let root = crate::archive::store_root(&session);
                let receipt = if args["dry_run"].as_bool() == Some(true) {
                    None
                } else {
                    let receipt = actions.receipt(op, "forget_range", &crate::forget::receipt_body(&args), None, p)?;
                    if let Some(line) = actions.state(&receipt)?.strip_prefix("done:") {
                        return Ok(line.to_owned());
                    }
                    Some(receipt)
                };
                p.check()?;
                let recent = tools.recent_user_lines();
                let job = tokio::task::spawn_blocking(move || crate::forget::tool(&root, &args, &recent));
                match tokio::time::timeout(crate::forget::ANSWER_WITHIN, job).await {
                    Ok(done) => {
                        let line = done.map_err(|e| anyhow::anyhow!("NOT_FORGOTTEN: the forget stopped ({e})"))??;
                        if let Some(receipt) = receipt {
                            actions.set_state(&receipt, &format!("done:This same forget_range call already ran: {line}"), p)?;
                        }
                        Ok(line)
                    }
                    Err(_) => Ok("Still forgetting: a large window takes longer and goes on by itself. Check it with dry_run true in a minute; do not call it again before.".into()),
                }
            }
            // ---- floating islands host (night 1022): islands/tools.rs ----
            "islands_put" | "islands_view" | "islands_remove" | "plan_edit" => {
                let host = crate::islands::host().context("ISLANDS_UNAVAILABLE: Floating Islands are not running in this Heimdall")?;
                // ---- night1202 islands (bug note 2026-11-30T23-00-00) ----
                // islands_view with every island hidden shows them again (`tools::view`); after it, the menu's Show
                // Islands is switched on the way the settings tool does it, so the setting and its check mark agree
                // and a restart does not hide them again.
                let reshow = name == "islands_view" && crate::islands::visibility::hidden();
                // ---- end night1202 islands ----
                let out = p.with(|| match name {
                    "islands_put" => crate::islands::tools::put(&host, &args),
                    "islands_view" => crate::islands::tools::view(&host, &args),
                    "islands_remove" => crate::islands::tools::remove(&host, &args),
                    _ => crate::islands::tools::plan_edit(&host, &args),
                });
                // ---- night1202 islands ----
                if reshow && !crate::islands::visibility::hidden() {
                    if let Some(menu) = self.menu.lock().unwrap().clone() {
                        crate::settings_tool::mark_agent_set();
                        menu(ui::UiAction::SetIslandsShown(true));
                    }
                }
                // ---- end night1202 islands ----
                out
            }
            // ---- end floating islands host ----
            // ---- islands list (bug note 2026-11-13T12-27-46): islands/list.rs, read-only ----
            "islands_list" => {
                let host = crate::islands::host().context("ISLANDS_UNAVAILABLE: Floating Islands are not running in this Heimdall")?;
                crate::islands::list::list(&host)
            }
            // ---- end islands list ----
            // Every menu setting (settings_tool.rs), through the menu's own actions; `personalise` is its older name for the
            // name, the user's name, the mark and the voice.
            #[cfg(all(target_os = "macos", not(feature = "public")))]
            "settings" if args["action"] == "open_phone_pairing" => p.with(|| {
                anyhow::ensure!(!self.lab() && crate::edition::PHONE && args == serde_json::json!({"action":"open_phone_pairing"}), "Pairing unavailable");
                ui::request_phone_pairing();
                Ok("Requested the pairing window on this Mac.".into())
            }),
            "settings" | "personalise" => self.settings_call(name, args, p).await,
            // ---- t3native ---- parity gap 11 (21 Nov): Heimdall T3 has no built-in agent to restart, and a reload would
            // only stop the relay's bridge and reopen it under the running thread: refused plainly, before anything is
            // queued.
            "reload_me" => { reload_allowed(crate::edition::RELAY_ONLY)?; Ok(format!(
                "Reload scheduled: {}; conversation preserved. End this turn now; do not call reload_me again. The supervisor reloads after the turn ends and adds the resume notice automatically.",
                actions.reload_reason(op, args["reason"].as_str(), p)?
            )) }
            _ => {
                let workers = self.workers.lock().unwrap().clone().context(
                    "T3_UNAVAILABLE: worker channel is not attached; Connect T3 · click",
                )?;
                workers.execute(name, args, op, p).await
            }
        }
    }
    /// Reads the pipeline's settings view with `f`; Err when the pipeline does not answer in time.
    async fn on_view(&self, p: &DeliveryPermit, f: impl FnOnce(&crate::settings_tool::View) -> Result<String> + Send + 'static) -> Result<String> {
        match self.on_pipeline(p, 10, move |pipeline| f(&pipeline.settings_view())).await? {
            Some(Ok(line)) => Ok(line),
            Some(Err(e)) => anyhow::bail!("{e}"),
            None => anyhow::bail!("NOT_CONFIRMED: Heimdall is busy; try again in a moment"),
        }
    }
    /// `settings` (list, get, set) and the older `personalise`: a change is planned on the pipeline against what the menu
    /// offers, sent through the menu's callback, then read back until it shows (at most about three seconds).
    async fn settings_call(&self, name: &str, args: Value, p: &DeliveryPermit) -> Result<String> {
        use crate::settings_tool as st;
        let personalise = name == "personalise";
        let action = if personalise {
            if args.as_object().is_none_or(|o| o.keys().all(|k| k == "wake_words")) { "personal" } else { "set" }
        } else {
            args["action"].as_str().unwrap_or("list")
        };
        let key = args["key"].as_str().map(str::to_owned);
        let item = args["item"].as_str().map(str::to_owned);
        let read = {
            let (key, item) = (key.clone(), item.clone());
            move |v: &st::View| -> Result<String> {
                if personalise {
                    return Ok(st::personal_line(v));
                }
                let key = key.as_deref().context("NOT_CHANGED: name a key")?;
                st::key(key)?;
                Ok(st::show(&v.get(key, item.as_deref())?))
            }
        };
        if crate::edition::PUBLIC && !personalise && key.as_deref() == Some("archive_search") {
            let cmd = match action {
                "get" => "status",
                "set" => args["value"].as_str().context("NOT_CHANGED: use enable or backfill")?,
                _ => anyhow::bail!("NOT_CHANGED: use get or set"),
            };
            return p.with(|| crate::embeddings::archive_command(&self.data.join("archive"), cmd));
        }
        // `reply_to` is the bridge's, not a menu row: sent there and answered at once.
        if action == "set" && !personalise && key.as_deref() == Some("reply_to") {
            let value = args.get("value").and_then(|v| v.as_str()).context("NOT_CHANGED: reply_to takes phone, mac or auto")?;
            return p.with(|| crate::remote::set_reply_to(value));
        }
        match action {
            "list" => self.on_view(p, |v| Ok(v.list())).await,
            "personal" => self.on_view(p, |v| Ok(format!("{}. {}", st::personal_line(v), crate::identity::choices(&v.voices)))).await,
            "get" => {
                let k = key.clone().context("NOT_CHANGED: get needs a key")?;
                self.on_view(p, move |v| {
                    let now = read(v)?;
                    let choices = v.choices(&k);
                    let what = agent::identity::tokens(st::key(&k)?.takes, &agent::identity::current());
                    Ok(if choices.is_empty() { format!("{k}: {now} (takes {what})") } else { format!("{k}: {now} (takes {what}; choices: {choices})") })
                })
                .await
            }
            "set" => {
                let plan = Arc::new(Mutex::new(None));
                let slot = plan.clone();
                let (planned_args, plan_read) = (args.clone(), read.clone());
                let before = self
                    .on_view(p, move |v| {
                        let made = if personalise {
                            st::plan_personalise(v, &planned_args)?
                        } else {
                            let key = planned_args["key"].as_str().context("NOT_CHANGED: set needs a key")?;
                            let value = planned_args.get("value").context("NOT_CHANGED: set needs a value")?;
                            st::plan(v, key, planned_args["item"].as_str(), value, planned_args["owner_asked"].as_str())?
                        };
                        *slot.lock().unwrap() = Some(made);
                        plan_read(v)
                    })
                    .await?;
                let plan: st::Plan = plan.lock().unwrap().take().context("NOT_CHANGED: nothing was planned")?;
                let menu = self.menu.lock().unwrap().clone().context("SETTINGS_UNAVAILABLE: the menu is not running in this Heimdall")?;
                if let Some(words) = &plan.agent_off_by {
                    let (k, w) = (key.clone().unwrap_or_default(), words.clone());
                    let _ = self.on_pipeline(p, 5, move |pipeline| { pipeline.record_agent_off(&k, &w); Ok(String::new()) }).await;
                }
                if !personalise && args.get("value").is_some_and(|v| st::show(v).eq_ignore_ascii_case(&before)) {
                    return Ok(format!("{} is already {before}.", key.unwrap_or_default()));
                }
                let changes = !plan.actions.is_empty();
                let off = plan.agent_off_by.is_some();
                p.with(|| {
                    // Review 1111: the menu applies this like Toby's click; a switch it makes is marked as the agent's.
                    if changes { st::mark_agent_set(); }
                    // Review 19 Nov (S2): the agent's own Control Apps change, so an off it makes is not taken as the user's.
                    if changes && key.as_deref() == Some("computer_control") { st::mark_agent_control(); }
                    for a in plan.actions { menu(a); }
                    Ok(())
                })?;
                // Turning itself off closes this run's delivery gate: no read-back can follow.
                if off {
                    return Ok(format!("{}: switching off now, as {} asked.", key.unwrap_or_default(), agent::identity::user()));
                }
                // Read back until the value changes and then holds for one more read (a personalise call sends several
                // actions); a read that times out leaves the change sent but unconfirmed.
                let mut now = before.clone();
                let mut confirmed = !changes;
                for _ in 0..15 {
                    if !changes { break; }
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    let r = read.clone();
                    let Ok(read_now) = self.on_view(p, move |v| r(v)).await else { continue };
                    let settled = read_now != before && read_now == now;
                    now = read_now;
                    if settled { confirmed = true; break; }
                }
                if !confirmed && now == before {
                    let what = key.clone().unwrap_or_else(|| "Personalisation".into());
                    return Ok(format!("{what}: sent to the menu, not yet shown (still {now}); check with get in a moment."));
                }
                let what = if personalise { "Personalisation".to_string() } else { key.unwrap_or_default() + &item.map(|i| format!(" ({i})")).unwrap_or_default() };
                let renamed = personalise && args.get("name").or(args.get("user_name")).is_some() || matches!(args["key"].as_str(), Some("name" | "user_name"));
                let tail = if renamed && now != before { " Your prompt reloads with the new names when this turn ends, conversation kept: end the turn now." } else { "" };
                Ok(if now == before {
                    format!("{what} stays {now}.{tail}")
                } else {
                    format!("{what}: {before} → {now}.{tail}")
                })
            }
            other => anyhow::bail!("NOT_CHANGED: unknown action {other}; list, get or set"),
        }
    }
    /// Toby's answers to every question of card `id` (a click, Send, or a spoken choice); committed once.
    pub fn answer_card(&self, id: &str, answers: &[agent::actions::AskAnswer], p: &DeliveryPermit) -> Result<agent::actions::Clicked> {
        self.actions
            .as_ref()
            .map_err(|e| anyhow::anyhow!(e.clone()))?
            .answer_card(id, answers, p)
    }
}

/// One question of an `ask` card as the island draws it.
/// ---- t3native ---- What a `speak` call is told while Heimdall T3 stays quiet for the installed Heimdall.
pub(crate) const QUIET_FOR_OTHER: &str = "Not spoken: another Heimdall is listening on this Mac, so this one stays quiet. The words are shown on the island.";

pub(crate) fn island_question(item: &agent::actions::AskItem) -> ui::agent_notice::AskQuestion {
    ui::agent_notice::AskQuestion {
        id: item.id.clone(),
        header: item.header.clone(),
        text: item.question.clone(),
        context: item.context.clone(), // night1126 mic-neon-cards: bug note 2026-11-23T21-16-48
        multi_select: item.multi_select,
        allow_other: item.allow_other, field: None,
        options: item.options.iter().map(|o| ui::agent_notice::AskOption { label: o.label.clone(), description: o.description.clone(), grant: grant_items(o.grant.as_ref()) }).collect(),
    }
}

/// What an option grants, as the card writes it out (approval grants, 4 Nov): each path as the hook keeps it
/// (`heimdall_emergency::grants::grant_path`: absolute, normalised), with the home folder as `~/` only when the path
/// lies inside it exactly, each login item by its name, and the new keychain file as the hook keeps it
/// (`grants::grant_keychain`, bug note 2026-11-04T23-01-22).
/// A batch of siblings in one narrow folder (bug note 2026-11-17T12-10-53, `grants::grant_batch`) is the folder once
/// with its children's names, and the deletes' measured size comes first (`size_on_disk`).
pub(crate) fn grant_items(grant: Option<&agent::actions::AskGrant>) -> Vec<ui::agent_notice::GrantItem> {
    use ui::agent_notice::GrantItem;
    let Some(g) = grant else { return vec![] };
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_else(|| "/var/empty".into());
    let vault = heimdall_home::home_dir();
    let home_form = |p: &std::path::Path| match p.strip_prefix(&home) {
        Ok(rest) if !rest.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => p.display().to_string(),
    };
    let keychain = |raw: &str| heimdall_emergency::grants::grant_keychain(raw, &home, &vault).map_or_else(|_| raw.trim().to_owned(), |p| home_form(&p));
    let mut items = vec![];
    if !g.delete.is_empty() {
        match heimdall_emergency::grants::grant_batch(g.folder.as_deref(), &g.delete, &home, &vault) {
            Ok(batch) => {
                let (bytes, complete) = size_on_disk(&batch.paths, std::time::Duration::from_millis(1500));
                items.push(GrantItem::Size { count: batch.paths.len(), bytes, complete });
                items.extend(batch.folders.iter().map(|(f, names)| GrantItem::Batch { folder: home_form(f), names: names.clone() }));
                items.extend(batch.loose.iter().map(|p| GrantItem::Delete(home_form(p))));
            }
            // Checked when the agent asked; drawn as given if that check no longer holds (the click is checked again).
            Err(_) => items.extend(g.delete.iter().map(|p| GrantItem::Delete(p.trim().to_owned()))),
        }
    }
    items.extend(g.login_items.iter().map(|n| GrantItem::LoginItem(n.trim().to_owned())));
    items.extend(g.keychain.iter().map(|k| GrantItem::Keychain(keychain(k))));
    // ---- night1201 system ----
    items.extend(g.launch_agent.iter().map(|a| GrantItem::LaunchAgent { label: a.label.clone(), plist: home_form(std::path::Path::new(&a.plist)) }));
    if let Some(mode) = &g.prune_transcripts { items.push(GrantItem::Prune(prune_lines(mode == "daily"))); }
    // ---- end night1201 system ----
    items.extend(g.tcc_reset.iter().map(|t| GrantItem::TccReset { service: t.service.clone(), bundle: t.bundle.clone() })); // night1213 grant-tcc
    items
}
// ---- night1201 system ----
/// The transcript prune as the card says it (bug note 2026-11-30T13-19-30): what goes, and when.
pub(crate) fn prune_lines(daily: bool) -> Vec<String> {
    let mut lines = vec!["Claude Code and Antigravity transcripts the Vault archive holds byte-exact, each checked first".to_owned()];
    if daily { lines.push("Now, then every morning".into()); }
    lines
}
// ---- end night1201 system ----

/// What deleting `paths` frees, in bytes on disk (allocated blocks, each hard-linked file once), and whether every
/// file was counted within `budget`. Symlinks count as themselves and are never followed, so a Hugging Face snapshot's
/// links to its blobs are not counted twice. A path that is gone counts nothing.
pub(crate) fn size_on_disk(paths: &[std::path::PathBuf], budget: std::time::Duration) -> (u64, bool) {
    use std::os::unix::fs::MetadataExt;
    let until = std::time::Instant::now() + budget;
    let mut seen = std::collections::HashSet::new();
    let mut stack: Vec<std::path::PathBuf> = paths.to_vec();
    let mut bytes = 0u64;
    while let Some(p) = stack.pop() {
        if std::time::Instant::now() >= until { return (bytes, false); }
        let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
        if m.nlink() <= 1 || seen.insert((m.dev(), m.ino())) {
            bytes = bytes.saturating_add(m.blocks().saturating_mul(512));
        }
        if m.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&p) { stack.extend(entries.flatten().map(|e| e.path())); }
        }
    }
    (bytes, true)
}

/// What a `computer` call's receipt keeps: its arguments with typed or set text (`text`) replaced by a digest, so a
/// replay of the same call still matches and the actions database never holds what was typed.
fn computer_receipt_body(args: &Value) -> String {
    let mut kept = args.clone();
    if let Some(text) = kept.get("text").and_then(Value::as_str).map(agent::body_digest) {
        kept["text"] = text.into();
    }
    kept.to_string()
}
// ---- Permission gates (bug note 2026-11-12T14-04-13) ----
/// `write_at_caret` needs no words of the owner's (Toby, 18 Nov 17:44: "when I say you write it, just write it… Why do
/// you have those arbitrary permissions where I never asked for them?"); `owner_asked` is optional and only read for
/// one thing: a quote found only in a line the spoken "write …" already wrote would paste that text twice (review,
/// night 16-17 Nov), so it is refused. Without a quote, the same text the spoken "write …" just wrote (his newest line
/// is that written line, nothing said since) is refused for the same reason (review 19 Nov). Returns the text.
fn write_at_caret_allowed(args: &Value, recent: &[String]) -> Result<String> {
    let text = args["text"].as_str().filter(|t| !t.is_empty()).context("NOT_WRITTEN: text is empty")?;
    let quote = heimdall_computer::asks::words(args["owner_asked"].as_str().unwrap_or(""));
    if !quote.is_empty() {
        let holds = |line: &String| heimdall_computer::asks::words(line).windows(quote.len()).any(|w| w == quote.as_slice());
        let written = |line: &&String| line.trim_start().starts_with(crate::pipeline::write_command::WRITTEN_PREFIX.trim_end());
        let (done, asked): (Vec<&String>, Vec<&String>) = recent.iter().partition(written);
        if done.into_iter().any(holds) && !asked.into_iter().any(holds) {
            anyhow::bail!("NOT_WRITTEN: those words were already written at the caret when {} said them; do not paste them again", agent::identity::user());
        }
    } else if let Some(last) = recent.last().and_then(|l| l.trim_start().strip_prefix(crate::pipeline::write_command::WRITTEN_PREFIX.trim_end())) {
        let (said, typed) = (heimdall_computer::asks::words(last), heimdall_computer::asks::words(text));
        if !typed.is_empty() && said.windows(typed.len()).any(|w| w == typed.as_slice()) {
            anyhow::bail!("NOT_WRITTEN: {} just had those words written at the caret by voice; do not paste them again", agent::identity::user());
        }
    }
    Ok(text.to_owned())
}
// ---- end permission gates ----
// ---- send on his request (Toby, 19 Nov 13:13: "Should Heimdall press return to send a message it typed?… When I say
// you can control it, you can fucking control it.") ----
/// `write_at_caret` with `send`: Return after the checked paste, when `owner_asked` is the owner's own recent words
/// asking to send (`heimdall_computer::asks::asks_to_send`). That is the whole check: no label, no confirmation step.
/// Buying and paying stay refused. False when `send` is not asked.
fn write_at_caret_send(args: &Value, recent: &[String]) -> Result<bool> {
    if args["send"].as_bool() != Some(true) {
        return Ok(false);
    }
    let Some(quote) = args["owner_asked"].as_str().filter(|q| !q.trim().is_empty()) else {
        anyhow::bail!("NOT_WRITTEN: send presses Return only when {} asked to send it; pass owner_asked quoting their recent words asking to send (\"send it\"), or write without send", agent::identity::user());
    };
    heimdall_computer::asks::asks_to_send(quote, recent)
        .map_err(|why| anyhow::anyhow!("NOT_WRITTEN: not sent and nothing pasted: {}; write without send", why.replace("{user}", &agent::identity::user())))?;
    Ok(true)
}
/// The paste's line, saying plainly when a send was asked and Return was not pressed (the paste was not seen exactly
/// once in the field), so the agent never reports it sent.
fn sent_line(send: bool, line: String) -> String {
    if send && !line.contains("then Return") {
        format!("{line}. NOT SENT: Return was not pressed, because the text was not seen exactly once in the field; tell {} it is typed but not sent.", agent::identity::user())
    } else {
        line
    }
}
// ---- end send on his request ----
// A find can move a window after an empty AX search, even if its reply is lost.
fn computer_repeatable(action: &str) -> bool {
    action == "see"
}
/// What a replay of a `computer` call answers: that it ran, never its read-back (which holds window and field text).
fn computer_replay_line(action: &str) -> String {
    if action == "find" {
        return "This find already ran. Its answer was not kept. Use see if the app is on the work screen, then done to put it back.".into();
    }
    format!("This same {action} call already ran; its answer is not kept, so look at the app's state before trying again: a second {action} could undo it.")
}
#[cfg(test)]
mod computer_receipt_tests {
    use super::*;

    #[test]
    fn control14_find_reserves_before_dispatch_and_keeps_no_picture() {
        assert!(!computer_repeatable("find"));
        assert!(computer_repeatable("see"));
        let actions = Actions::open(std::path::Path::new(":memory:")).unwrap();
        let permit = std::sync::Arc::new(agent::delivery::DeliveryGate::new(true)).permit().unwrap();
        let id = actions.receipt("op", "computer", "find", None, &permit).unwrap();
        assert!(actions.begin_once(&id, &permit).unwrap());
        assert!(!actions.begin_once(&id, &permit).unwrap());
        let state = format!("done:{}", computer_replay_line("find"));
        actions.set_state(&id, &state, &permit).unwrap();
        assert_eq!(actions.state(&id).unwrap(), state);
        assert!(!actions.begin_once(&id, &permit).unwrap());
    }

    /// Bug note 2026-11-12T14-04-13 (Toby, 18 Nov 17:44: "when I say you write it, just write it"): the tool writes
    /// with no words of his, no phrase and no Control Apps; only a line the spoken "write …" already wrote is refused.
    #[test]
    fn write_at_caret_needs_no_words_of_his() {
        let recent = vec!["Heimdall, put my address in there".to_string()];
        let call = |args: Value| write_at_caret_allowed(&args, &recent);
        assert_eq!(call(serde_json::json!({"text":"Main St 1"})).unwrap(), "Main St 1", "no owner_asked at all");
        assert_eq!(call(serde_json::json!({"text":"Main St 1","owner_asked":"words he never said"})).unwrap(), "Main St 1");
        assert_eq!(call(serde_json::json!({"text":"Main St 1","owner_asked":"put my address in there"})).unwrap(), "Main St 1");
        assert!(format!("{:#}", call(serde_json::json!({"text":""})).unwrap_err()).starts_with("NOT_WRITTEN:"));
        let written = vec![format!("{}write type hello there", crate::pipeline::write_command::WRITTEN_PREFIX)];
        let e = write_at_caret_allowed(&serde_json::json!({"text":"hello there","owner_asked":"write type hello there"}), &written).unwrap_err();
        let e = format!("{e:#}");
        assert!(e.starts_with("NOT_WRITTEN:") && !e.contains("{user}"), "a line already written is not pasted twice: {e}");
        // Review 19 Nov: without owner_asked too, the text the voice command just wrote is not pasted again.
        let e = format!("{:#}", write_at_caret_allowed(&serde_json::json!({"text":"hello there"}), &written).unwrap_err());
        assert!(e.starts_with("NOT_WRITTEN:") && !e.contains("{user}"), "{e}");
        let mut later = written.clone();
        later.push("now write hello there again".into());
        assert_eq!(write_at_caret_allowed(&serde_json::json!({"text":"hello there"}), &later).unwrap(), "hello there", "asked again after it");
        assert_eq!(write_at_caret_allowed(&serde_json::json!({"text":"something else"}), &written).unwrap(), "something else");
    }

    /// Toby, 19 Nov 13:13: a write he asked to send is pasted and sent in one call on his words asking to send; without
    /// them it is refused before anything is pasted; buying stays refused; a Return that did not happen is said plainly.
    #[test]
    fn write_at_caret_sends_on_his_request_to_send() {
        let recent = vec!["write I'll be there at six in the chat and send it".to_string()];
        let send = |args: Value| write_at_caret_send(&args, &recent);
        assert!(!send(serde_json::json!({"text":"I'll be there at six"})).unwrap(), "no send asked");
        assert!(send(serde_json::json!({"text":"I'll be there at six","send":true,"owner_asked":"and send it"})).unwrap());
        for args in [
            serde_json::json!({"text":"x","send":true}),
            serde_json::json!({"text":"x","send":true,"owner_asked":"write I'll be there at six"}),
            serde_json::json!({"text":"x","send":true,"owner_asked":"send it now please"}),
        ] {
            let e = format!("{:#}", send(args.clone()).unwrap_err());
            assert!(e.starts_with("NOT_WRITTEN:") && !e.contains("{user}"), "{args}: {e}");
        }
        let money = vec!["send the money to Anna".to_string()];
        let e = format!("{:#}", write_at_caret_send(&serde_json::json!({"text":"50","send":true,"owner_asked":"send the money"}), &money).unwrap_err());
        assert!(e.contains("buying and paying"), "{e}");
        // The result line: sent, or plainly not sent.
        let ok = "WRITTEN: 20 characters pasted at the caret (checked in Discord), then Return".to_string();
        assert_eq!(sent_line(true, ok.clone()), ok);
        let unsent = sent_line(true, "PASTED, NOT CONFIRMED: Discord's field can't be read back; 20 characters were pasted at the caret".into());
        assert!(unsent.contains("NOT SENT"), "{unsent}");
        assert!(!sent_line(false, "WRITTEN: 3 characters".into()).contains("NOT SENT"));
    }

    /// Review C5: typed and set text never reaches the receipts database; the replay line holds no read-back.
    #[test]
    fn receipts_keep_a_digest_of_typed_text_not_the_text() {
        let args = serde_json::json!({"action":"type","app":"Discord","title":"Message #general","text":"my secret plan"});
        let body = computer_receipt_body(&args);
        assert!(!body.contains("secret") && body.contains(&agent::body_digest("my secret plan")), "{body}");
        assert_eq!(body, computer_receipt_body(&args), "the same call keeps the same body, so its replay matches");
        assert_ne!(body, computer_receipt_body(&serde_json::json!({"action":"type","app":"Discord","title":"Message #general","text":"other"})));
        let press = serde_json::json!({"action":"press","app":"Discord","title":"Mute"});
        assert_eq!(computer_receipt_body(&press), press.to_string(), "no text, nothing to hide");
        assert!(!computer_replay_line("type").contains('“'), "no read-back in the replay line");
    }

    /// Review 14 Nov: the computer tool's refusals name the configured user before anything records them (the scoped
    /// relay log, a receipt, the result); its crate writes `{user}`.
    #[test]
    fn computer_refusals_name_the_user_before_they_are_recorded() {
        // The crate's own words (never a real call here: the gate reads the live settings).
        let off: Result<String> = Err(anyhow::anyhow!("COMPUTER_OFF: controlling apps is off. {{user}} turns it on in Heimdall's menu (Control Apps)."));
        let e = computer_named(off).unwrap_err().to_string();
        assert!(e.starts_with("COMPUTER_OFF:") && !e.contains("{user") && e.contains(&agent::identity::user_start()), "{e}");
        assert_eq!(computer_named(Ok("Pressed “Mute”; {user} asked".into())).unwrap(), format!("Pressed “Mute”; {} asked", agent::identity::user()));
    }
}

/// The island's answer to one question, as the agent's ledger takes it.
pub(crate) fn ask_answer(a: &ui::agent_notice::QuestionAnswer) -> agent::actions::AskAnswer {
    agent::actions::AskAnswer { question_id: a.question_id.clone(), labels: a.labels.clone(), other: a.other.clone() }
}

/// A lab run's T3 pairing store: always empty, never the Keychain (`McpActions::lab`).
struct NoPairing;
impl t3::CredentialStore for NoPairing {
    fn load(&self) -> Result<Option<t3::client::Credential>> { Ok(None) }
    fn save(&self, _: &t3::client::Credential) -> Result<()> { anyhow::bail!("a lab run keeps no T3 pairing") }
}

#[cfg(test)]
struct TestCredentials;
#[cfg(test)]
impl t3::CredentialStore for TestCredentials {
    fn load(&self) -> Result<Option<t3::client::Credential>> {
        // Non-T3 app tests isolate Pi's wake stream from a startup authentication notice.
        // This token is fake and can only discover the lab's fake runtime file.
        Ok(Some(t3::client::Credential { token: "fake-app-test-token".into(), expires_ms: agent::now_ms()+30*24*60*60*1000, environment: "fake-app-test".into(), revoked: false }))
    }
    fn save(&self, _: &t3::client::Credential) -> Result<()> { anyhow::bail!("test credentials are read-only") }
}

/// What the voice leaves out of a `speak` line (`agent::speakable`: links, source lists, paths), shown on the island as
/// text instead. A failed notice never costs the line its speech.
fn show_left_out(actions: &Actions, text: &str, op: &str, p: &DeliveryPermit) {
    let left = agent::speakable::clean(text).left_out;
    if left.is_empty() {
        return;
    }
    if let Err(e) = actions.notice(&format!("{op}:left-out"), &left.join("\n"), "info", None, p) {
        eprintln!("speech: the links left out of a spoken line were not shown: {e:#}");
    }
}
// ---- t3native ----
/// `reload_me`'s answer in the relay-only app (parity gap 11, 21 Nov): Heimdall T3 and the public edition.
pub const T3_NO_RELOAD: &str = "NOT_RELOADED: Heimdall has no built-in agent to reload. You are a T3 thread: a changed skill or tool reaches you in your next T3 session, and Heimdall's own parts restart with Heimdall itself. Nothing was scheduled; carry on with this turn.";
/// Whether `reload_me` may queue a reload: never in the relay-only app, where it is refused with [`T3_NO_RELOAD`].
pub fn reload_allowed(t3: bool) -> anyhow::Result<()> {
    anyhow::ensure!(!t3, "{T3_NO_RELOAD}");
    Ok(())
}
#[cfg(test)]
mod t3_reload_tests {
    /// Parity gap 11 (21 Nov): Heimdall T3 refuses reload_me plainly (nothing queued, so the relay's bridge is never
    /// stopped under its thread); the other editions schedule it as before.
    #[test]
    fn reload_me_is_refused_plainly_in_heimdall_t3() {
        let e = super::reload_allowed(true).unwrap_err().to_string();
        assert!(e.starts_with("NOT_RELOADED") && e.contains("no built-in agent") && e.contains("Nothing was scheduled"), "{e}");
        assert!(super::reload_allowed(false).is_ok());
    }
}
// ---- end t3native ----
// ---- dup1214 ----
#[cfg(test)]
mod held_provenance_tests {
    use super::*;
    use crate::bridge::speech_policy::Provenance;
    struct Synth(Arc<Mutex<Vec<String>>>);
    impl speak::Synthesizer for Synth {
        fn synthesize(&mut self, text: &str, _: &str, _: &dyn Fn() -> bool) -> Result<speak::Audio> {
            self.0.lock().unwrap().push(text.into());
            Ok(speak::Audio { samples: vec![0.1; 160], sample_rate: 16000, first_audio_ms: 0., synthesis_ms: 1. })
        }
    }
    struct Output;
    impl speak::AudioOutput for Output { fn output(&mut self, _: &speak::Audio, _: &dyn Fn() -> bool) -> Result<()> { Ok(()) } }

    /// Bug note 2026-12-14T17-34-11, follow-up: a relay answer held for the arrival settle came back as a second chat
    /// bubble, since its replay was said as a line of its own. Held under its message, it is said under that message
    /// later, as at once: its spoken record names it (one row). A line held with no provenance is still said, under
    /// none, even when a different message is in scope at the replay (never merged into it, never suppressed).
    #[test]
    fn a_line_held_for_the_arrival_settle_is_said_later_under_the_message_it_voices() {
        let d = tempfile::tempdir().unwrap();
        let tools = crate::bridge::Tools::new(d.path(), d.path());
        tools.mcp_actions.attach(ui::Ui::handle(), Arc::new(|_, _, _| Ok(())), Arc::new(|_, _| Ok(())), Arc::new(|_, _| Ok(()))).unwrap();
        let synthesized = Arc::new(Mutex::new(vec![]));
        tools.test_guarded_speech_queue(Synth(synthesized.clone()), Output);
        tools.toby.set_quiet(std::time::Duration::ZERO);
        tools.speech_policy.arrived(capture::host_now_ns());
        let p = tools.agent_enabled.permit().unwrap();
        let relay = Provenance { origin: vec!["emergency-cover:mirror:mcp_t:2107".into()], call: None, answers: None };
        let held = relay.scope(|| tools.mcp_actions.say(&tools, "Both crews have the update.", "en", "final-reply:a", &p)).unwrap();
        assert_eq!(held, Host::HELD_FOR_ARRIVAL);
        assert_eq!(tools.mcp_actions.say(&tools, "Disk is almost full.", "en", "final-reply:b", &p).unwrap(), Host::HELD_FOR_ARRIVAL);
        assert!(tools.speech_policy.test_notice_provenance().is_empty(), "nothing queued during the settle");
        // The settle is over; another message's scope is open on this thread when the held lines are released.
        tools.speech_policy.test_age_held(90 * 1_000_000_000);
        let decoy = Provenance { origin: vec!["emergency-cover:mirror:mcp_t:9999".into()], call: Some("speak:other".into()), answers: None };
        decoy.scope(|| tools.mcp_actions.replay_held(&tools));
        assert!(tools.speech_policy.test_held().is_empty(), "both released");
        assert_eq!(tools.speech_policy.test_notice_provenance(), [relay, Provenance::default()],
            "each said under what it was held under, not the scope it was released in");
        for _ in 0..2 { tools.test_finish_speech().unwrap(); }
        assert_eq!(*synthesized.lock().unwrap(), ["Both crews have the update.", "Disk is almost full."], "both said, once each");
    }
}
// ---- end dup1214 ----
#[cfg(test)]
mod runtime_started_tests {
    use super::*;
    /// Install check, 30 Nov 18:14: persona threads answered "T3 Code is not connected yet" because the agent's tools
    /// attach before the agent's runtime exists. The handle comes when that runtime starts (`runtime_started`).
    #[test]
    fn t3_calls_from_plain_threads_get_the_agents_runtime_once_it_starts() {
        let d = tempfile::tempdir().unwrap();
        let m = Host::new(d.path());
        m.attach(ui::Ui::handle(), Arc::new(|_, _, _| Ok(())), Arc::new(|_, _| Ok(())), Arc::new(|_, _| Ok(()))).unwrap();
        assert!(m.t3_client().is_none(), "attached outside a runtime: no handle yet (the 18:14 failure)");
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        m.runtime_started(rt.handle().clone());
        assert!(m.t3_client().is_some(), "the agent's runtime started: persona threads reach T3");
    }
}
// Bug note 2026-12-15T02-53-07 (review of the first fix): a task result's reply, from `say_as` to `t3::told`.
#[cfg(test)]
#[path = "result_receipt_tests.rs"]
mod result_receipt_tests;
