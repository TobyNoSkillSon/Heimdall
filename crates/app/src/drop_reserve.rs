//! A notch drop's place held from its moment while its contents are still being made ready, so that words Toby finishes
//! meanwhile wait for it: what he drops while asking goes with that request as one turn, never alone and never with a
//! later, unrelated line (review 14 Dec: an image read for a QR code came back to the live loop after his final had
//! made its turn, and so did files that Photos or Mail only promised).
//!
//! Two cases:
//! - **An image to read for a QR invite** (friends.rs `intake`): its place is held at once; reading the image, redeeming
//!   an invite and describing what is left (`drops::describe`) all run on a thread of their own, never on the live loop.
//! - **Files only promised** by the app they came from: the island sends `UiAction::DropPromised` at the drop and the
//!   files as `PromisedFiles` with the same `at_ms` when they land (`ui/src/island/mac/drop/mod.rs`). main.rs's
//!   callback routes those files here on the main thread (`Promises::fulfil`), so they reach the waiting drop even
//!   while the live loop is busy, and never become a drop of their own, however late.
//!
//! The live loop holds the place with `DropHold::dropped_reserved` (pipeline/drops.rs, its limit `READ_LIMIT` or
//! `PROMISE_LIMIT` from the moment it was told); a final bound to it waits until its message is written or the limit
//! passes. The worker always writes before then (`MARGIN` early):
//! - what is ready, screened: an invite (a link, or an image whose QR code is one) never reaches the agent, and nothing
//!   of an image is sent before it was read;
//! - an empty message when nothing is left for the agent (every item was an invite): no line and no wake;
//! - or, when it cannot be ready in time, a local island notice, and only what was ready and screened (`withheld`:
//!   items never read, with a line naming each image not sent; empty when that is nothing, `not_arrived` always).
//!   Nothing is promised to follow: contents that land after that stay in the drops folder, are said on the island
//!   (`TOO_LATE`), and never become a drop or a wake of their own.
//!
//! Every outcome, ready, empty or failed, is written on the hold's channel and then nudges the live loop
//! (pipeline/actions.rs `hold_reserved`), which never waits for it.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use ui::drop::Dropped;

use crate::drops::Message;

/// How long a drop of promised files holds its place at most: a photo Photos keeps on this Mac lands in about a second;
/// one it must fetch from iCloud may not, and then the turn goes without it rather than wait on.
pub(crate) const PROMISE_LIMIT: Duration = Duration::from_secs(12);
/// The worker writes its message this long before the place's limit, so the hold never has to use its stand-in.
pub(crate) const MARGIN: Duration = Duration::from_millis(400);
/// A promise nobody took or that was settled is forgotten after this long.
const FORGET: Duration = Duration::from_secs(600);

/// The island's line when promised files did not land in time (or the app sent none).
pub(crate) const NOT_ARRIVED: &str = "Dropped file didn't arrive in time";
/// The island's line when promised files land after their place was given up.
pub(crate) const TOO_LATE: &str = "Dropped file arrived too late to go with your words; drop it again";

/// What a held drop became on its worker.
#[derive(Debug)]
pub(crate) enum Outcome {
    /// Its message, screened (empty when nothing is left for the agent).
    Ready(Message),
    /// It could not be made ready in time: the message says so, and the island says `notice`.
    Failed { message: Message, notice: &'static str },
}

impl Outcome {
    pub(crate) fn message(&self) -> &Message {
        match self {
            Outcome::Ready(m) | Outcome::Failed { message: m, .. } => m,
        }
    }
}

/// How long until `by`, none once it passed.
fn left(by: Instant) -> Duration {
    by.saturating_duration_since(Instant::now())
}

/// A message with nothing for the agent (pipeline/drops.rs drops it: no line, no wake).
pub(crate) fn empty(label: String) -> Message {
    Message { lines: vec![], images: vec![], label }
}

/// The message for promised files that did not land: empty (what they were is not known; the island says it), never
/// described as coming later.
pub(crate) fn not_arrived() -> Message {
    empty("files".into())
}

/// `describe` on its own thread, waited for until `by`; then the drop by its paths alone.
fn describe_by(d: Dropped, by: Instant, describe: fn(&Dropped) -> Message) -> Message {
    let quick = crate::drops::paths_only(&d);
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("notch-drop-describe".into()).spawn(move || {
        let _ = tx.send(describe(&d));
    });
    if spawned.is_err() {
        return quick;
    }
    rx.recv_timeout(left(by)).unwrap_or(quick)
}

/// The message for promised files, by `by`: they land on `files` (`Promises::attach`), then are described.
/// None by `by`, or none at all: `not_arrived`, failed; the promise is closed in `promises` first, so files
/// landing later are said on the island (`TOO_LATE`) and go nowhere.
pub(crate) fn await_promised(
    files: Receiver<Dropped>,
    at_ms: u64,
    by: Instant,
    promises: &Promises,
    describe: fn(&Dropped) -> Message,
) -> Outcome {
    match files.recv_timeout(left(by)) {
        Ok(d) if !d.items.is_empty() => Outcome::Ready(describe_by(d, by, describe)),
        Ok(_) => Outcome::Failed { message: not_arrived(), notice: NOT_ARRIVED },
        Err(_) => {
            promises.close(at_ms);
            // Landed between the wait's end and the close: too late all the same, and said so.
            let late = files.try_recv().is_ok_and(|d| !d.items.is_empty());
            Outcome::Failed { message: not_arrived(), notice: if late { TOO_LATE } else { NOT_ARRIVED } }
        }
    }
}

/// What became of a promised drop's files the island handed on (`Promises::fulfil`, `UiAction::PromisedFiles`).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Fulfil {
    /// They went to the place held for them (or nothing landed and it is let go).
    Taken,
    /// Their place was given up before they landed, or is no longer known (forgotten after `FORGET`): kept in the
    /// drops folder, said on the island, sent nowhere. A promised drop's files are never taken for a new drop.
    Late,
    /// No place was ever held for them (Loki's private mode let it go, or the drop had no stamp): the drop path takes
    /// them as the drop they are, now.
    Ordinary,
}

#[derive(Debug)]
enum Slot {
    /// Promised; `files` landed before the live loop attached its worker, `to` once it did.
    Waiting { files: Option<Dropped>, to: Option<Sender<Dropped>>, since: Instant },
    /// Handed on, or given up.
    Closed { since: Instant },
    /// Let go before any place was held (Loki's private mode): its files take the drop path when they land.
    Released { since: Instant },
}

impl Slot {
    fn since(&self) -> Instant {
        match self {
            Slot::Waiting { since, .. } | Slot::Closed { since } | Slot::Released { since } => *since,
        }
    }
}

/// Promised drops by their island moment (`Dropped::at_ms`): the main thread promises and fulfils, the live loop
/// attaches the worker that waits for them (or releases them to Loki), the worker closes one it gave up on.
#[derive(Debug, Default)]
pub(crate) struct Promises(Mutex<HashMap<u64, Slot>>);

/// The app's one table of promised drops.
pub(crate) fn promises() -> &'static Promises {
    static P: OnceLock<Promises> = OnceLock::new();
    P.get_or_init(Promises::default)
}

impl Promises {
    /// The island promised files dropped at `at_ms` (main thread, before the live loop hears of it). No stamp: nothing
    /// to match them by, so they take the ordinary path when they land.
    pub(crate) fn promise(&self, at_ms: u64, now: Instant) {
        if at_ms == 0 {
            return;
        }
        let mut slots = self.0.lock().unwrap();
        slots.retain(|_, s| now.saturating_duration_since(s.since()) < FORGET);
        slots.insert(at_ms, Slot::Waiting { files: None, to: None, since: now });
    }

    /// The island's files for a promised drop (main thread): to the place held for them, or kept until the live loop
    /// attaches its worker. A drop with no items is the island's word that nothing landed: the waiting worker gives up
    /// at once. A stamp no longer known is late, however late: forgetting a promise never turns its files into a drop.
    pub(crate) fn fulfil(&self, d: &Dropped) -> Fulfil {
        if d.at_ms == 0 {
            return Fulfil::Ordinary;
        }
        let mut slots = self.0.lock().unwrap();
        let Some(slot) = slots.get_mut(&d.at_ms) else {
            return if d.items.is_empty() { Fulfil::Taken } else { Fulfil::Late };
        };
        match slot {
            Slot::Released { .. } => {
                slots.remove(&d.at_ms);
                Fulfil::Ordinary
            }
            Slot::Closed { .. } if d.items.is_empty() => Fulfil::Taken,
            Slot::Closed { .. } => Fulfil::Late,
            Slot::Waiting { to: Some(to), since, .. } => {
                let since = *since;
                let sent = to.send(d.clone()).is_ok();
                *slot = Slot::Closed { since };
                if sent || d.items.is_empty() { Fulfil::Taken } else { Fulfil::Late }
            }
            Slot::Waiting { files, .. } => {
                *files = Some(d.clone());
                Fulfil::Taken
            }
        }
    }

    /// The live loop holds the place of the drop promised at `at_ms`: the files come on the returned receiver (at once
    /// when they already landed). `None`: nothing was promised there (or it was let go).
    pub(crate) fn attach(&self, at_ms: u64) -> Option<Receiver<Dropped>> {
        let mut slots = self.0.lock().unwrap();
        let slot = slots.get_mut(&at_ms)?;
        let Slot::Waiting { files, to, since } = slot else { return None };
        let since = *since;
        let (tx, rx) = mpsc::channel();
        match files.take() {
            Some(d) => {
                let _ = tx.send(d);
                *slot = Slot::Closed { since };
            }
            None => *to = Some(tx),
        }
        Some(rx)
    }

    /// The worker gave up on the drop promised at `at_ms`: files landing from now on are late.
    pub(crate) fn close(&self, at_ms: u64) {
        if let Some(slot) = self.0.lock().unwrap().get_mut(&at_ms) {
            let since = slot.since();
            *slot = Slot::Closed { since };
        }
    }

    /// No place is held (Loki's private mode takes drops as his typed message): files that already landed are
    /// returned; files landing later take the drop path (`Fulfil::Ordinary`).
    pub(crate) fn release(&self, at_ms: u64) -> Option<Dropped> {
        let mut slots = self.0.lock().unwrap();
        let slot = slots.get_mut(&at_ms)?;
        let since = slot.since();
        match std::mem::replace(slot, Slot::Released { since }) {
            Slot::Waiting { files: Some(files), .. } => {
                slots.remove(&at_ms);
                Some(files)
            }
            Slot::Waiting { .. } | Slot::Released { .. } => None,
            closed @ Slot::Closed { .. } => {
                *slots.get_mut(&at_ms).unwrap() = closed;
                None
            }
        }
    }
}

/// A line on the island about a held drop (main thread or a worker).
pub(crate) fn notice(ui: Option<ui::Ui>, text: &'static str) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    eprintln!("drop: {text}");
    if let Some(ui) = ui {
        let id = format!("drop-reserve-{}", N.fetch_add(1, Ordering::Relaxed));
        ui.send(ui::UiUpdate::AgentNotice(ui::agent_notice::AgentNotice::line(id, text, ui::agent_notice::NoticeKind::Warning)));
    }
}

#[cfg(test)]
#[path = "drop_reserve_tests.rs"]
mod tests;
