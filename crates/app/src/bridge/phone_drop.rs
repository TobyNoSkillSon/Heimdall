//! A phone attachment turn's acknowledgement (remote/attachments.rs `dispatch`, `Tools::send_phone_drop`). The phone
//! is told `sent` only once the agent's durable spool holds the delivery under the phone turn's own id (queued, held
//! for the relay, sent or taken), or the model has it. A command waiting in the supervisor's in-memory channel is not
//! sent: the supervisor can stop, crash or refuse it after that (review 14 Dec: the endpoint recorded `sent` there).
//!
//! The answer is one of three:
//! - Accepted: the bridge returned and its record of the exact id says the delivery is there (`phone_drop_answer`).
//! - Refused: nothing went, for certain. Agent off or the gate closed, validation or the journal before the bridge was
//!   asked, a message the bridge rejected before spooling it, or the command dropped unhandled (the supervisor stopped,
//!   its permit lapsed, the endpoint stopped waiting first). The endpoint frees the turn for an identical retry.
//! - Uncertain (`DeliveryUncertain`): it may have gone. A bridge error once it was asked, the supervisor gone while it
//!   was being handed over, no word within the wait while it was being handed over, or a spool record that ended at
//!   once. The endpoint answers `pending` and never sends it again (remote.rs `Live::turn_refused`).
//!
//! The phone turn (remote.rs) is ended only by its own id, never as "the live phone turn": a typed, spoken or attachment
//! turn that began while this one waited is newer and keeps its route. Refused before the hand-over: the endpoint ends
//! it (`remote::phone_turn_refused`), then frees the claim. Refused after it: the supervisor ends it by its delivery id
//! (`answer_handed`) before the endpoint hears, while the claim still stands, so an identical retry under the same id is
//! never the turn ended. Either way one `turn_end`. Uncertain: the turn, its delivery binding and its reply route stay,
//! bounded by the turn's own limit, and its delivery's fate ends it if it fails (`remote::follow_phone_delivery`).
//!
//! One state word decides between a timeout's refusal and a late hand-over: the supervisor may hand the turn to the
//! bridge only by moving it from queued to handing, and the endpoint gives up only by moving it from queued to
//! abandoned. Exactly one wins, so a turn the endpoint refused is never sent later.
use super::*;
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};

/// How long the endpoint waits for the supervisor's word before the turn is refused (never handed) or pending. With
/// the voice message's wait for speech-to-text before it (`remote_listen::LISTEN_WAIT`, 25 s) it stays inside the
/// phone bridge's 60 s wait for a `send` (HeimdallRemote bridge `Attachment.sendTimeout`).
pub(crate) const PHONE_DROP_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

const QUEUED: u8 = 0;
const HANDING: u8 = 1;
const ABANDONED: u8 = 2;

/// The supervisor's word on one phone attachment turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PhoneDropAnswer {
    /// In the spool under the phone turn's own id, or with the model.
    Accepted,
    /// Nothing went.
    Refused(String),
    /// It may have gone.
    Uncertain(String),
}
impl PhoneDropAnswer {
    fn into_result(self) -> Result<()> {
        match self {
            Self::Accepted => Ok(()),
            Self::Refused(why) => Err(WindowActionRejected(why).into()),
            Self::Uncertain(why) => Err(DeliveryUncertain(why).into()),
        }
    }
}

/// A phone attachment turn that may have reached the agent (or may still): never sent again, the phone told pending.
#[derive(Debug)]
pub(crate) struct DeliveryUncertain(pub(crate) String);
impl std::fmt::Display for DeliveryUncertain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}
impl std::error::Error for DeliveryUncertain {}

/// Whether a failed phone attachment turn is a definite refusal (its claim may be freed): anything but
/// `DeliveryUncertain`, anywhere in the error's chain.
pub(crate) fn delivery_refused(e: &anyhow::Error) -> bool {
    !e.chain().any(|c| c.is::<DeliveryUncertain>())
}

/// The supervisor's half, carried by `Command::PhoneDrop`. Dropped unanswered, it tells the endpoint whether the bridge
/// had been asked (`handing`).
pub(crate) struct PhoneDropAck {
    tx: SyncSender<PhoneDropAnswer>,
    state: Arc<AtomicU8>,
}
/// The endpoint's half (`wait`).
pub(crate) struct PhoneDropWait {
    rx: Receiver<PhoneDropAnswer>,
    state: Arc<AtomicU8>,
}

pub(crate) fn phone_drop_ack() -> (PhoneDropAck, PhoneDropWait) {
    let (tx, rx) = sync_channel(1);
    let state = Arc::new(AtomicU8::new(QUEUED));
    (PhoneDropAck { tx, state: state.clone() }, PhoneDropWait { rx, state })
}

impl PhoneDropAck {
    /// The bridge is about to be asked. False when the endpoint already gave up on the turn: it must not be sent.
    pub(crate) fn handing(&self) -> bool {
        matches!(self.state.compare_exchange(QUEUED, HANDING, Ordering::AcqRel, Ordering::Acquire), Ok(_) | Err(HANDING))
    }
    /// The word before the bridge was asked (only ever a refusal). Nothing else is done: the endpoint ends its own turn
    /// by its id, and it may have stopped waiting and freed the claim already, so the turn under this id may by now be
    /// an identical retry's, which nothing here may end.
    pub(crate) fn answer(self, answer: PhoneDropAnswer) {
        let _ = self.tx.try_send(answer);
    }
    /// The word once the bridge was asked (`handing`). A definite refusal ends that exact turn first (remote.rs
    /// `delivery_failed`, matched by its delivery id, so a newer turn is never touched) and only then tells the endpoint,
    /// which still holds the claim until it hears: no identical retry can exist yet, and a refusal that comes after the
    /// endpoint stopped waiting (it answered pending) still lets the Mac speak again. Accepted or Uncertain leave the turn
    /// and its reply route alone: the delivery's own fate decides from here (remote.rs `follow_phone_delivery`), and a
    /// turn that may have gone is never ended as if it had not.
    pub(crate) fn answer_handed(self, echo: &str, answer: PhoneDropAnswer) {
        if matches!(answer, PhoneDropAnswer::Refused(_)) { crate::remote::delivery_failed(echo); }
        self.answer(answer);
    }
}

impl PhoneDropWait {
    /// Ok once the supervisor answered Accepted within `within`. A refusal is an ordinary error; a turn that may have
    /// gone is `DeliveryUncertain`.
    pub(crate) fn wait(self, within: std::time::Duration) -> Result<()> {
        match off_runtime(|| self.rx.recv_timeout(within)) {
            Ok(answer) => answer.into_result(),
            Err(RecvTimeoutError::Disconnected) => self.unanswered("the agent's supervisor dropped it"),
            Err(RecvTimeoutError::Timeout) => self.unanswered(&format!("no word from the agent within {} s", within.as_secs())),
        }
    }
    fn unanswered(&self, why: &str) -> Result<()> {
        match self.state.compare_exchange(QUEUED, ABANDONED, Ordering::AcqRel, Ordering::Acquire) {
            // Never handed to the bridge, and now it never will be.
            Ok(_) | Err(ABANDONED) => Err(WindowActionRejected(format!("Not sent: {why}")).into()),
            // Handed over: an answer that arrived meanwhile counts, else it may have gone.
            Err(_) => match self.rx.try_recv() {
                Ok(answer) => answer.into_result(),
                Err(_) => Err(DeliveryUncertain(format!("It may have reached the agent: {why}")).into()),
            },
        }
    }
}

/// The answer for a phone attachment turn from the bridge's result for it (`send_dropped` under `echo`) and the spool's
/// record of `echo` (`agent::Bridge::delivery_fate`). Every `Ok` of `send_text_with_images` comes after its row under
/// the given id is committed (or the row was there already); the record is read back so that a row that ended at once
/// (failed, cancelled, a duplicate of an old one) is never reported sent.
pub(super) fn phone_drop_answer(sent: &Result<Option<String>>, echo: &str, fate: impl FnOnce(&str) -> Result<agent::DeliveryFate>) -> PhoneDropAnswer {
    use agent::DeliveryFate as F;
    match sent {
        Ok(Some(id)) if id == echo => PhoneDropAnswer::Accepted,
        Ok(Some(_)) => PhoneDropAnswer::Uncertain("delivered under another id".into()),
        Ok(None) => match fate(echo) {
            Ok(F::Waiting | F::Taken | F::Moved(_)) => PhoneDropAnswer::Accepted,
            Ok(F::Ended) => PhoneDropAnswer::Uncertain("its delivery ended at once".into()),
            Err(e) => PhoneDropAnswer::Uncertain(format!("its delivery could not be read back: {e:#}")),
        },
        // Checked before anything is spooled (`send_text_with_images`).
        Err(e) if e.downcast_ref::<agent::MessageRejected>().is_some() => PhoneDropAnswer::Refused(format!("{e:#}")),
        Err(e) => PhoneDropAnswer::Uncertain(format!("{e:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn tools() -> (tempfile::TempDir, Arc<Tools>) {
        let dir = tempfile::tempdir().unwrap();
        let tools = Arc::new(Tools::new(dir.path(), dir.path()));
        tools.agent_enabled.store(true, Ordering::Release);
        (dir, tools)
    }
    /// A phone turn's command as the supervisor takes it from the channel.
    fn phone_drop(command: Command) -> (String, String, PhoneDropAck) {
        match command {
            Command::Scoped { command, .. } => match *command {
                Command::PhoneDrop { text, echo, ack, .. } => (text, echo, ack),
                _ => panic!("a phone drop"),
            },
            _ => panic!("a scoped command"),
        }
    }
    /// `send_phone_drop_within` on its own thread, with a supervisor `respond` plays from the channel.
    fn send_with(respond: impl FnOnce(mpsc::UnboundedReceiver<Command>) + Send + 'static, wait: Duration) -> Result<()> {
        let (_dir, tools) = tools();
        let (tx, rx) = mpsc::unbounded_channel();
        *tools.agent_commands.lock().unwrap() = Some(tx);
        let supervisor = std::thread::spawn(move || respond(rx));
        let sent = tools.send_phone_drop_within("look at this".into(), vec![], "0b3e8a5e-8d43-4c1f-9d5c-6c1a6b3c2f10".into(), wait);
        supervisor.join().unwrap();
        sent
    }
    fn uncertain(r: &Result<()>) -> bool {
        r.as_ref().err().is_some_and(|e| !delivery_refused(e))
    }

    /// The gap: queued into the supervisor's channel alone counted as sent. A supervisor that never answers: not sent,
    /// and a definite refusal (it was never handed over), so the supervisor that takes it later must not send it.
    #[test]
    fn queued_in_the_channel_alone_is_not_sent() {
        let (late, took) = std::sync::mpsc::channel();
        let r = send_with(move |mut rx| { late.send(rx.blocking_recv().unwrap()).unwrap(); }, Duration::from_millis(100));
        assert!(r.is_err() && !uncertain(&r), "{r:?}");
        let (text, echo, ack) = phone_drop(took.recv().unwrap());
        assert_eq!((text.as_str(), echo.as_str()), ("look at this", "0b3e8a5e-8d43-4c1f-9d5c-6c1a6b3c2f10"), "under the phone turn's exact id");
        assert!(!ack.handing(), "a turn the endpoint gave up on is never handed to the bridge");
    }

    #[test]
    fn accepted_is_sent() {
        let r = send_with(|mut rx| {
            let (_, _, ack) = phone_drop(rx.blocking_recv().unwrap());
            assert!(ack.handing());
            ack.answer(PhoneDropAnswer::Accepted);
        }, Duration::from_secs(5));
        assert!(r.is_ok(), "{r:?}");
    }

    #[test]
    fn a_definite_refusal_frees_the_turn() {
        let r = send_with(|mut rx| {
            let (_, _, ack) = phone_drop(rx.blocking_recv().unwrap());
            ack.answer(PhoneDropAnswer::Refused("Agent is off".into()));
        }, Duration::from_secs(5));
        assert!(r.is_err() && !uncertain(&r), "{r:?}");
    }

    #[test]
    fn a_bridge_failure_after_handing_is_pending() {
        let r = send_with(|mut rx| {
            let (_, _, ack) = phone_drop(rx.blocking_recv().unwrap());
            assert!(ack.handing());
            ack.answer(PhoneDropAnswer::Uncertain("Pi exited".into()));
        }, Duration::from_secs(5));
        assert!(uncertain(&r), "{r:?}");
    }

    /// The supervisor crashed (its task gone, the ack dropped) while handing the turn to the bridge: it may have gone.
    #[test]
    fn a_crash_while_handing_is_pending() {
        let r = send_with(|mut rx| {
            let (_, _, ack) = phone_drop(rx.blocking_recv().unwrap());
            assert!(ack.handing());
            drop(ack);
        }, Duration::from_secs(5));
        assert!(uncertain(&r), "{r:?}");
    }

    /// Handed over but no word within the wait (a slow Pi, a stuck transport): pending, never refused.
    #[test]
    fn no_word_after_handing_is_pending() {
        let (late, took) = std::sync::mpsc::channel();
        let r = send_with(move |mut rx| {
            let (_, _, ack) = phone_drop(rx.blocking_recv().unwrap());
            assert!(ack.handing());
            late.send(ack).unwrap();
        }, Duration::from_millis(100));
        assert!(uncertain(&r), "{r:?}");
        took.recv().unwrap().answer(PhoneDropAnswer::Accepted); // a late answer reaches no one and changes nothing
    }

    /// The supervisor dropped the command unhandled (its loop ended, the permit lapsed, Shutdown): nothing went.
    #[test]
    fn a_command_dropped_unhandled_is_refused() {
        let r = send_with(|mut rx| { drop(rx.blocking_recv().unwrap()); }, Duration::from_secs(5));
        assert!(r.is_err() && !uncertain(&r), "{r:?}");
    }

    /// The channel closed (supervisor stopped) or never there: refused at once, nothing queued.
    #[test]
    fn a_closed_or_missing_supervisor_refuses() {
        let (_dir, tools) = tools();
        let r = tools.send_phone_drop_within("x".into(), vec![], "e".into(), Duration::from_secs(5));
        assert!(r.is_err() && !uncertain(&r), "{r:?}");
        let (tx, rx) = mpsc::unbounded_channel();
        drop(rx);
        *tools.agent_commands.lock().unwrap() = Some(tx);
        let r = tools.send_phone_drop_within("x".into(), vec![], "e".into(), Duration::from_secs(5));
        assert!(r.is_err() && !uncertain(&r), "{r:?}");
    }

    /// Agent off: refused before anything is queued.
    #[test]
    fn agent_off_refuses_before_queueing() {
        let (_dir, tools) = tools();
        tools.agent_enabled.store(false, Ordering::Release);
        let (tx, mut rx) = mpsc::unbounded_channel();
        *tools.agent_commands.lock().unwrap() = Some(tx);
        let r = tools.send_phone_drop_within("x".into(), vec![], "e".into(), Duration::from_secs(5));
        assert!(r.is_err() && !uncertain(&r), "{r:?}");
        assert!(rx.try_recv().is_err(), "nothing queued");
    }

    /// pending1214: the supervisor's word once the bridge was asked, against the phone turn (remote.rs). A definite
    /// refusal ends that exact turn, by its delivery, before the endpoint hears it, with one `turn_end`; a newer turn,
    /// and a turn whose delivery may have gone or went, keep their routes.
    #[test]
    #[cfg(feature = "phone")]
    fn a_handed_answer_ends_only_its_own_refused_turn() {
        use crate::remote::{phone_turn, phone_turn_began_with, phone_turn_delivery, phone_turn_id, HUB};
        let _g = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (sub, rx) = HUB.subscribe(1024);
        let ids: Vec<String> = (0..5).map(|_| uuid::Uuid::new_v4().to_string()).collect();
        let ends = || -> Vec<String> {
            rx.try_iter().filter(|f| f.starts_with("event: turn_end\n"))
                .filter_map(|f| f.split("data: ").nth(1).and_then(|d| serde_json::from_str::<serde_json::Value>(d.trim()).ok()))
                .filter_map(|v| v["turn"].as_str().map(str::to_owned)).filter(|t| ids.contains(t)).collect()
        };
        let begin = |id: &str| { phone_turn_began_with(Some(id.to_owned())); phone_turn_delivery(id); };
        let handed = |id: &str, answer: PhoneDropAnswer| -> Result<()> {
            let (ack, wait) = phone_drop_ack();
            assert!(ack.handing());
            ack.answer_handed(id, answer);
            wait.wait(Duration::from_secs(1))
        };
        let (refused, newer, older, unsure, sent) = (ids[0].as_str(), ids[1].as_str(), ids[2].as_str(), ids[3].as_str(), ids[4].as_str());

        // Refused, alone: ended before the endpoint's wait returns, once.
        begin(refused);
        let r = handed(refused, PhoneDropAnswer::Refused("too long".into()));
        assert!(r.is_err() && !uncertain(&r), "{r:?}");
        assert!(!phone_turn(), "the Mac speaks again");
        assert_eq!(ends(), vec![refused.to_owned()]);

        // Refused while a newer turn runs: only the replacement's turn_end for the older one, the newer one goes on.
        begin(older);
        begin(newer);
        let r = handed(older, PhoneDropAnswer::Refused("too long".into()));
        assert!(r.is_err() && !uncertain(&r), "{r:?}");
        assert_eq!(phone_turn_id().as_deref(), Some(newer));
        assert_eq!(ends(), vec![older.to_owned()]);

        // Uncertain or Accepted: the turn, its delivery and route stay.
        begin(unsure);
        let r = handed(unsure, PhoneDropAnswer::Uncertain("Pi exited".into()));
        assert!(uncertain(&r), "{r:?}");
        assert_eq!(phone_turn_id().as_deref(), Some(unsure));
        begin(sent);
        assert!(handed(sent, PhoneDropAnswer::Accepted).is_ok());
        assert_eq!(phone_turn_id().as_deref(), Some(sent));
        assert_eq!(ends(), vec![newer.to_owned(), unsure.to_owned()], "only the replacements' turn_ends");
        HUB.unsubscribe(sub);
    }

    /// Before the hand-over the supervisor answers and nothing else: the endpoint may have stopped waiting and freed
    /// the claim, and the turn under that id may be an identical retry's, which this must never end.
    #[test]
    #[cfg(feature = "phone")]
    fn an_unhanded_refusal_never_touches_the_phone_turn() {
        use crate::remote::{phone_turn_began_with, phone_turn_delivery, phone_turn_id, HUB};
        let _g = crate::remote::tests::ROUTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (sub, rx) = HUB.subscribe(1024);
        let retry = uuid::Uuid::new_v4().to_string();
        // The endpoint gave up on the first attempt (abandoned), freed it, and the identical retry began.
        let (ack, wait) = phone_drop_ack();
        assert!(wait.wait(Duration::from_millis(1)).is_err());
        phone_turn_began_with(Some(retry.clone()));
        phone_turn_delivery(&retry);
        assert!(!ack.handing(), "abandoned: never handed");
        ack.answer(PhoneDropAnswer::Refused("The phone stopped waiting for this turn".into()));
        assert_eq!(phone_turn_id().as_deref(), Some(retry.as_str()), "the retry's turn goes on");
        assert!(!rx.try_iter().any(|f| f.starts_with("event: turn_end\n") && f.contains(&retry)));
        HUB.unsubscribe(sub);
    }

    #[test]
    fn uncertainty_survives_context_and_nothing_else_counts_as_it() {
        let e = anyhow::Error::new(DeliveryUncertain("x".into())).context("attachment turn");
        assert!(!delivery_refused(&e));
        assert!(delivery_refused(&anyhow::anyhow!("Agent supervisor stopped")));
        assert!(delivery_refused(&anyhow::Error::new(WindowActionRejected("Agent is off".into()))));
    }

    #[test]
    fn the_answer_follows_the_bridge_and_its_record_of_the_exact_id() {
        use agent::DeliveryFate as F;
        let echo = "turn-1";
        let never = |_: &str| -> Result<F> { panic!("not read") };
        assert_eq!(phone_drop_answer(&Ok(Some(echo.into())), echo, never), PhoneDropAnswer::Accepted);
        assert!(matches!(phone_drop_answer(&Ok(Some("other".into())), echo, never), PhoneDropAnswer::Uncertain(_)));
        for fate in [F::Waiting, F::Taken, F::Moved("wake".into())] {
            assert_eq!(phone_drop_answer(&Ok(None), echo, |id| { assert_eq!(id, echo); Ok(fate.clone()) }), PhoneDropAnswer::Accepted);
        }
        assert!(matches!(phone_drop_answer(&Ok(None), echo, |_| Ok(F::Ended)), PhoneDropAnswer::Uncertain(_)));
        assert!(matches!(phone_drop_answer(&Ok(None), echo, |_| Err(anyhow::anyhow!("spool locked"))), PhoneDropAnswer::Uncertain(_)));
        assert!(matches!(phone_drop_answer(&Err(agent::MessageRejected.into()), echo, never), PhoneDropAnswer::Refused(_)));
        // Off after the bridge may have spooled it, Pi gone mid-write, anything unknown: it may have gone.
        assert!(matches!(phone_drop_answer(&Err(anyhow::Error::new(agent::delivery::DeliveryBlocked { written: 0, total: 9 })), echo, never), PhoneDropAnswer::Uncertain(_)));
        assert!(matches!(phone_drop_answer(&Err(anyhow::anyhow!("Pi exited")), echo, never), PhoneDropAnswer::Uncertain(_)));
    }

    /// Against a real spool (a failed start's stand-in, no model): a phone drop under its echo is queued durably under
    /// that exact id and Accepted; the same id again, its row failed meanwhile, is never reported sent.
    #[test]
    fn a_spooled_phone_drop_is_accepted_under_its_exact_id() -> Result<()> {
        let t = tempfile::tempdir()?;
        let settings = Settings { dry_run: false, ..Default::default() };
        let (data, session) = (t.path().join("data"), t.path().join("data/archive/session-phone-drop"));
        std::fs::create_dir_all(&session)?;
        let mut b = unavailable(&settings, &data, &session, "fixture".into())?;
        let gate = Arc::new(agent::delivery::DeliveryGate::new(true));
        let echo = "6f1d2c3b-4a5e-4f60-8172-93a4b5c6d7e8";
        tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
            let sent = send_dropped(&mut b, "look at this", &[], Some(gate.permit()?), Some(echo)).await;
            assert!(matches!(sent, Ok(None)), "queued while the agent is down: {sent:?}");
            assert_eq!(phone_drop_answer(&sent, echo, |id| b.delivery_fate(id)), PhoneDropAnswer::Accepted);
            assert_eq!(b.last_queued()?.unwrap()["uuid"], echo);
            let spool = rusqlite::Connection::open(super::super::startup::spool_path(&settings, &data, &session)?)?;
            spool.execute("UPDATE deliveries SET state='failed' WHERE id=?1", [echo])?;
            let again = send_dropped(&mut b, "look at this", &[], Some(gate.permit()?), Some(echo)).await;
            assert!(matches!(again, Ok(None)), "{again:?}");
            assert!(matches!(phone_drop_answer(&again, echo, |id| b.delivery_fate(id)), PhoneDropAnswer::Uncertain(_)));
            Ok::<_, anyhow::Error>(())
        })
    }
}
