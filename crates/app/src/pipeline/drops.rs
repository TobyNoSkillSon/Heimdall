//! When a drop onto the notch reaches the agent ("While I'm talking to you I can just drop it …
//! it will actually be sent to you at the end of my speech, so that you don't randomly get some image").
//!
//! A drop is bound to his utterances, never to "the next final": each utterance of his microphones (one per microphone
//! from its speech start to its final, pauses inside it included) is placed on the capture clock, and a drop waits on
//! the utterances its moment falls in, from what is known of his speech at the time of asking:
//! - **Live at the drop**: speech that started at or before it and had not stopped. A start reported after the drop
//!   still counts from when it was captured (bug note 14 Dec 21:23: the start was captured 887 ms before he dropped a
//!   link and reported 0.2 s after it; the old rule wanted a start at or after the drop, and the link went alone at the
//!   grace's end, 3.6 s later, in the middle of his words). A captured start includes the listener's pre-roll (up to
//!   1 s of audio kept from before speech was detected, listen/src/engine.rs), so those 887 ms are pre-roll and his
//!   first words, not his words alone. Only a start before the drop whose speech also stopped before it is not live.
//! - Else **just finished**: speech that stopped at most `END_WAIT` before the drop whose final was not out yet: not
//!   in at the conductor, and not necessarily out of the listener, which ends a line at the latest `FINALIZE_BY` after
//!   its last voice. A final out before the drop made its turn already, or would have with nothing delaying it on the
//!   way (a command check, a busy conductor): a delay never moves a drop onto an earlier line, so speech the listener
//!   began after that final, and reported after it, keeps the drop.
//! - Else **starting within `GRACE`** after it. With none of these it goes alone, as his typed message ("Toby dropped
//!   onto the notch: …"), at `GRACE` + `DETECT_LAG`: detection reports a start a little after it happened.
//! - With them: the same speech on another of his microphones (a copy that overlaps one of them in time: another Mac
//!   microphone, the phone's live microphone), and his next words: lines that start by `END_WAIT` after where they all
//!   stopped (after a line that made no turn), with their copies. The reach is measured from the first ones only: a
//!   line is never chained on from a line that was itself only "next".
//!
//! A line that is not his (another voice, a listened guest, playback, Heimdall's own voice or its echo, the wake sound:
//! `DropHold::not_his`) never holds a drop or takes it: the drop is bound as if that line had not been said.
//!
//! The turn made from one of those utterances (`admit_agent_final`, his words with the drop's lines and images, one
//! wake) takes it, whichever path admits the final: the early send, the phone's copy that wins, a final a command
//! check held back. Only the final that ended that utterance takes it, never the newest final in its place. Speech live
//! at the drop takes it on any line of his microphones no check called someone else's (night 1130: the drop, his
//! hands' act, makes the wake); speech just finished, begun after the drop or next takes it only on a line his voice
//! print verified (`toby_line`): a later line nobody verified is never read as his request. A final of an utterance
//! the drop is not bound to never takes it: a delayed final of speech that ended before the drop, a later unrelated
//! line, another voice. Drops go in the order he dropped them (the island's moment), not the order they were handed on.
//!
//! A held drop goes alone when what it waits on is over without a turn for it: `AFTER_FINAL` after the last final
//! (a final that stays archive-only, a line no check verified), and never while a final of his is still on its way to
//! a turn (a command check holds it, the phone's copy is awaited, it is parked: at most `SPEECH_LIMIT`); speech with
//! words whose final never comes, `FINAL_WAIT` after it stopped; speech that stops without words (a cough), `END_WAIT`
//! after it stopped; a microphone that closes, `END_WAIT` after its last sign; speech with no end at all,
//! `SPEECH_LIMIT` after its last sign. A drop whose turn the agent never gets (a stop phrase, Agent off) stays as
//! context with that turn's words, like a screenshot taken with them. A turn whose admission fails before the agent
//! had its words gives its drops back, to go alone (`DropHold::restore`): never lost, never sent twice.
//!
//! A drop with nothing in it (a QR invite redeemed, a file promise cancelled: no lines and no images) is never sent and
//! never makes a wake.
//!
//! The island's animation plays at the drop either way. Describing a drop (files read, images converted) runs on its
//! own thread; a turn that needs it first waits at most `DESCRIBE_WAIT`, then sends it by its paths alone. A
//! **reserved** drop (`dropped_reserved`: a file promise or a QR screening still running) is never waited on: its
//! message is taken when written (`try_recv`). It never goes alone before that or its limit, and the final of his line
//! that would take it is parked before admission (`admit_or_park`) until then, his later lines behind it in order, so
//! a late screened file joins that one turn: never a second command, and never a stand-in while it can still come.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::drops::Message;

/// How long a drop waits for Toby to start speaking before it goes alone.
pub(crate) const GRACE: Duration = Duration::from_millis(3000);
/// Speech detection reports a start this much after it happened, at most: the alone timer waits this much longer.
pub(crate) const DETECT_LAG: Duration = Duration::from_millis(600);
/// A held drop whose utterance ended without becoming the agent's turn goes alone this long after its final.
pub(crate) const AFTER_FINAL: Duration = Duration::from_millis(2500);
/// Speech that stopped without a final (no words: a cough, typing) releases its drops this long after it stopped; a
/// drop this soon after his speech stopped still joins it; speech starting again this soon is the same request.
pub(crate) const END_WAIT: Duration = Duration::from_secs(4);
/// Speech with words that stopped has a final on its way (a slow transcription, delayed processing): its drops wait
/// this long for it before they go alone.
pub(crate) const FINAL_WAIT: Duration = Duration::from_secs(15);
/// A held drop with speech that never ends goes alone this long after the last sign of speech; a final held on its
/// way to a turn is waited for at most this long.
pub(crate) const SPEECH_LIMIT: Duration = Duration::from_secs(30);
/// The listener ends a line at the latest this long after its last voice: the Smart Turn ceiling (`long_silence_ms`
/// in `models/smart-turn/toby-policy.json`, 2.5 s; 1.5 s without it, listen/src/engine.rs). A line whose speech
/// stopped this long before a drop had its final out before it, however late that final reached the conductor.
pub(crate) const FINALIZE_BY: Duration = Duration::from_millis(2500);
/// A capture time further back than this is on a clock this one cannot be compared with (a replay's, a test's): it
/// counts as the moment it was heard.
pub(crate) const CLOCK_TRUST: Duration = Duration::from_secs(120);
/// While a final of his is on its way to a turn, a drop whose words are finished looks again this often; so does a
/// reserved drop whose message is not written, and a parked final.
pub(crate) const RECHECK: Duration = Duration::from_millis(250);
/// A reserved drop waits for its message at most this long after it was dropped, whatever limit it was given.
pub(crate) const RESERVE_LIMIT: Duration = SPEECH_LIMIT;
/// A final parked for a reserved drop waits at most this long.
pub(crate) const PARK_LIMIT: Duration = FINAL_WAIT;
/// A turn or the timer waits at most this long for a drop's message to be written (never for a reserved one).
const DESCRIBE_WAIT: Duration = Duration::from_secs(3);
/// Utterances kept for binding while drops wait; the oldest finished one goes first past this.
const KEEP: usize = 64;

/// A capture-clock time (host ns) on this clock: `now` less how long ago it was captured, `host_now` being the capture
/// clock's now. A time ahead of the capture clock, further back than `CLOCK_TRUST`, or from a replay counts as `now`.
pub(crate) fn capture_instant(ns: u64, host_now: u64, now: Instant, replay: bool) -> Instant {
    let ago = Duration::from_nanos(host_now.saturating_sub(ns));
    if replay || ns > host_now || ago > CLOCK_TRUST {
        return now;
    }
    now.checked_sub(ago).unwrap_or(now)
}

/// When the island took a drop (`Dropped::at_ms`, the wall clock) on this clock: a file promise or a QR scan may hand it
/// to the conductor later. No stamp, or one this clock cannot be compared with, counts as `now`.
pub(crate) fn drop_instant(at_ms: u64, wall_now_ms: u64, now: Instant) -> Instant {
    let ago = Duration::from_millis(wall_now_ms.saturating_sub(at_ms));
    if at_ms == 0 || at_ms > wall_now_ms || ago > CLOCK_TRUST {
        return now;
    }
    now.checked_sub(ago).unwrap_or(now)
}

/// A drop with nothing to send: no lines and no images (a redeemed QR invite, a cancelled file promise).
fn blank(m: &Message) -> bool {
    m.lines.is_empty() && m.images.is_empty()
}

/// A drop's message: ready, or still being written on its own thread (with its paths-only stand-in). A reserved one
/// (`limit`) is never waited on.
#[derive(Debug)]
enum Body {
    Ready(Message),
    Pending { rx: Receiver<Message>, quick: Message, limit: Option<Instant> },
}

impl Body {
    /// Takes a message written meanwhile, without waiting; a writer that ended without one leaves its stand-in.
    fn poll(&mut self) {
        let written = match self {
            Body::Ready(_) => return,
            Body::Pending { rx, quick, .. } => match rx.try_recv() {
                Ok(m) => m,
                Err(TryRecvError::Disconnected) => std::mem::replace(quick, Message { lines: vec![], images: vec![], label: String::new() }),
                Err(TryRecvError::Empty) => return,
            },
        };
        *self = Body::Ready(written);
    }

    /// The limit of a reserved drop whose message is not written yet.
    fn reserved(&self) -> Option<Instant> {
        match self {
            Body::Pending { limit, .. } => *limit,
            Body::Ready(_) => None,
        }
    }

    /// Its message: a reserved one as written by now or its stand-in, at once; any other waits up to `DESCRIBE_WAIT`.
    fn get(self) -> Message {
        match self {
            Body::Ready(m) => m,
            Body::Pending { rx, quick, limit: Some(_) } => rx.try_recv().unwrap_or(quick),
            Body::Pending { rx, quick, limit: None } => rx.recv_timeout(DESCRIBE_WAIT).unwrap_or(quick),
        }
    }
}

#[derive(Debug)]
struct Held {
    message: Body,
    /// When it was dropped (the island's moment, on this clock).
    at: Instant,
    /// Given back by a turn that failed before the agent had it (`restore`): it goes alone at once.
    free: bool,
}

/// A drop a turn took: its moment and its message (`DropHold::restore` gives it back).
#[derive(Debug)]
pub(crate) struct Taken {
    pub(crate) at: Instant,
    pub(crate) message: Message,
}

/// How a drop is tied to an utterance: speech live at its moment (or the same speech on another microphone), or near
/// it (just finished, starting within the grace, his next words). Only a verified line of his takes a drop it is near.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tie {
    Live,
    Near,
}

/// One utterance of his microphones: from its speech start to its final. Times are on this clock: `start` and `end`
/// where the capture clock put them, the others when they were heard.
#[derive(Clone, Debug)]
struct Utt {
    key: u64,
    source: String,
    start: Instant,
    /// Where his speech in it stopped (a pause inside it clears it again).
    end: Option<Instant>,
    /// When that stop was heard.
    ended_at: Option<Instant>,
    /// Where speech went on after a stop in it (`speech_start` within `END_WAIT`): a final that ends before one of these
    /// leaves the speech from there to an utterance of its own.
    resumed: Vec<Instant>,
    /// Its newest sign of speech.
    last: Instant,
    /// Words were heard in it: a final is on its way.
    words: bool,
    /// Its final came (the newest time it was handled, a replay included), and that final's end as the listener
    /// reported it.
    final_at: Option<Instant>,
    final_ns: Option<u64>,
    /// When its final first reached the conductor (a replay never moves it).
    first_in: Option<Instant>,
    /// Its microphone closed or lost audio, or it stopped long ago without a final: over, with no final.
    closed: bool,
    /// Its final is not his (another voice, a guest, playback, Heimdall's own voice or echo): it binds nothing.
    not_his: bool,
}

impl Utt {
    /// Its final is not in and it is not over.
    fn open(&self) -> bool {
        self.final_at.is_none() && !self.closed
    }

    /// Where its speech stopped; `None` while he still speaks in it.
    fn stop(&self) -> Option<Instant> {
        match self.end {
            Some(e) => Some(e),
            None if self.open() => None,
            None => Some(self.last),
        }
    }

    /// Its final was out by `at`: in at the conductor, or ended by the listener (`FINALIZE_BY` after its speech stopped)
    /// however late it arrives. It made its turn, or would have with nothing delaying it.
    fn out_by(&self, at: Instant) -> bool {
        self.first_in.is_some_and(|f| f <= at) || self.end.is_some_and(|e| e + FINALIZE_BY <= at)
    }

    /// When a drop that waits on it alone goes.
    fn release(&self) -> Instant {
        if let Some(at) = self.final_at {
            at + AFTER_FINAL
        } else if self.closed {
            self.last + END_WAIT
        } else if let Some(heard) = self.ended_at {
            heard + if self.words { FINAL_WAIT } else { END_WAIT }
        } else {
            self.last + SPEECH_LIMIT
        }
    }
}

/// Whether two utterances on different microphones overlap in time: the same speech heard twice.
fn overlaps(a: &Utt, b: &Utt) -> bool {
    a.source != b.source && a.stop().is_none_or(|s| b.start <= s) && b.stop().is_none_or(|s| a.start <= s)
}

/// Adds to `tied` the utterances of `fresh` that overlap one of `tied[from..]` on another microphone, with its tie.
/// One pass: a copy's copy is not looked for.
fn copies<'a>(fresh: &[&'a Utt], tied: &mut Vec<(&'a Utt, Tie)>, from: usize) {
    let end = tied.len();
    for &u in fresh {
        if tied.iter().any(|(t, _)| t.key == u.key) {
            continue;
        }
        let found = tied[from..end].iter().find(|(t, _)| overlaps(t, u)).map(|&(_, tie)| tie);
        if let Some(tie) = found {
            tied.push((u, tie));
        }
    }
}

/// A final of his parked before admission while a reserved drop it would take is unwritten (`admit_or_park`).
struct Parked {
    final_: super::AgentFinal,
    since: Instant,
}

impl std::fmt::Debug for Parked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parked").field("id", &self.final_.observation.id).field("since", &self.since).finish()
    }
}

/// The drops waiting for Toby's words, and his microphones' utterances they may wait on.
#[derive(Debug, Default)]
pub(crate) struct DropHold {
    held: Vec<Held>,
    utts: Vec<Utt>,
    next: u64,
    /// Set while the conductor replays listen events a command check held back (`drain_command_events`): this hold
    /// saw each of them when it first came, so only a replayed final counts again (its turn may come now).
    pub(super) replaying: bool,
    /// His finals parked for a reserved drop, oldest first.
    parked: VecDeque<Parked>,
    /// Tests: place listen events on the capture clock in a replay rig, as the live app does.
    #[cfg(test)]
    pub(super) live_clock: bool,
}

impl DropHold {
    /// A drop arrived.
    #[cfg(test)]
    pub(crate) fn dropped(&mut self, message: Message, at: Instant) {
        self.held.push(Held { message: Body::Ready(message), at, free: false });
    }

    /// A drop arrived; its message comes on `rx` when written (`quick` if it never does).
    pub(crate) fn dropped_pending(&mut self, rx: Receiver<Message>, quick: Message, at: Instant) {
        self.held.push(Held { message: Body::Pending { rx, quick, limit: None }, at, free: false });
    }

    /// A drop arrived whose message is still being screened (a file promise, a QR code read on its own thread): it
    /// comes on `rx` when written, an empty message if there is nothing to send; `quick` if the writer ends without one
    /// or `limit` passes first (at most `RESERVE_LIMIT` after `at`). Never waited on: until then it never goes alone,
    /// and the final of the line that would take it is parked (`awaits_reserved`). Whoever writes it nudges the timer
    /// (`Pipeline::drop_tick`); the timer looks again every `RECHECK` regardless.
    pub(crate) fn dropped_reserved(&mut self, rx: Receiver<Message>, quick: Message, at: Instant, limit: Instant) {
        let limit = limit.min(at + RESERVE_LIMIT);
        self.held.push(Held { message: Body::Pending { rx, quick, limit: Some(limit) }, at, free: false });
    }

    /// Whether an utterance of his is open at `now`: speaking, or stopped `END_WAIT` ago at most with its final not in.
    pub(crate) fn is_open(&self, now: Instant) -> bool {
        self.utts.iter().any(|u| {
            u.open()
                && !u.not_his
                && match u.end {
                    None => now < u.last + SPEECH_LIMIT,
                    Some(e) => now <= e + END_WAIT,
                }
        })
    }

    fn add(&mut self, source: &str, start: Instant, now: Instant) -> &mut Utt {
        if self.utts.len() >= KEEP {
            if let Some(i) = self.utts.iter().position(|u| !u.open()) {
                self.utts.remove(i);
            } else {
                self.utts.remove(0);
            }
        }
        self.next += 1;
        self.utts.push(Utt {
            key: self.next,
            source: source.to_owned(),
            start,
            end: None,
            ended_at: None,
            resumed: vec![],
            last: now,
            words: false,
            final_at: None,
            final_ns: None,
            first_in: None,
            closed: false,
            not_his: false,
        });
        self.utts.last_mut().unwrap()
    }

    /// Toby's speech started on `source` (one of his microphones) at `started` (capture time, on this clock). Speech
    /// going on again within `END_WAIT` of a stop whose final has not come is the same utterance (a pause in it), until
    /// a final says otherwise (`speech_final`).
    pub(crate) fn speech_start(&mut self, source: &str, started: Instant, now: Instant) {
        if self.replaying {
            return;
        }
        if let Some(u) = self.utts.iter_mut().rev().find(|u| u.source == source && u.open()) {
            match u.end {
                None => {
                    u.last = now;
                    return;
                }
                Some(e) if started <= e + END_WAIT => {
                    u.end = None;
                    u.ended_at = None;
                    u.resumed.push(started);
                    u.last = now;
                    return;
                }
                // It stopped long before with no final (no words): over.
                Some(_) => u.closed = true,
            }
        }
        self.add(source, started, now);
    }

    /// More of his words (a partial, a segment) on `source`; `started` is where they begin (capture time, on this
    /// clock). Words with no open utterance (speech going on after a split at a speaker change) start one, unless they
    /// are older than its last final there.
    pub(crate) fn speech_continues(&mut self, source: &str, started: Instant, now: Instant) {
        if self.replaying {
            return;
        }
        if let Some(u) = self.utts.iter_mut().rev().find(|u| u.source == source && u.open()) {
            u.last = now;
            u.words = true;
            return;
        }
        let older = self.utts.iter().filter(|u| u.source == source && u.final_at.is_some()).filter_map(|u| u.end).max();
        if older.is_some_and(|e| started <= e) {
            return;
        }
        self.add(source, started, now).words = true;
    }

    /// His speech stopped on `source` at `ended` (capture time, on this clock); its final may still come.
    pub(crate) fn speech_end(&mut self, source: &str, ended: Instant, now: Instant) {
        if self.replaying {
            return;
        }
        if let Some(u) = self.utts.iter_mut().rev().find(|u| u.source == source && u.open()) {
            if u.end.is_none() {
                u.end = Some(ended.max(u.start));
                u.ended_at = Some(now);
            }
            u.last = now;
        }
    }

    /// The final of his utterance on `source`: `end_ns` as the listener reported its end, `start` and `end` on this
    /// clock. It closes the open utterance it belongs to: the newest there that started by its end (a stale final
    /// of speech that stopped long ago is never taken for newer speech). Speech that went on there after its end (a
    /// pause this hold took for one utterance, the listener for two lines) is an utterance of its own from where it
    /// went on.
    pub(crate) fn speech_final(&mut self, source: &str, end_ns: u64, start: Instant, end: Instant, now: Instant) {
        if self.replaying {
            if let Some(u) = self.utts.iter_mut().rev().find(|u| u.source == source && u.final_ns == Some(end_ns)) {
                u.final_at = Some(now);
            }
            return;
        }
        let i = self
            .utts
            .iter()
            .rposition(|u| u.source == source && u.open() && u.start <= end)
            .or_else(|| self.utts.iter().rposition(|u| u.source == source && u.final_at.is_none() && u.start <= end));
        let u = match i {
            Some(i) => &mut self.utts[i],
            None => self.add(source, start.min(end), now),
        };
        // The listener's next line: speech that went on after this final's end, with what is known of it.
        let next = u.resumed.iter().copied().filter(|&r| r > end).min().map(|r| (r, u.end.filter(|&e| e >= r), u.ended_at, u.last));
        u.resumed.clear();
        if next.is_some() {
            // Its own speech stopped where this final ends; the stop known now is the next line's.
            u.end = None;
            u.ended_at = None;
        }
        if u.end.is_none() {
            u.end = Some(end.max(u.start));
        }
        if u.ended_at.is_none() {
            u.ended_at = Some(now);
        }
        u.words = true;
        u.last = now;
        u.final_at = Some(now);
        if u.first_in.is_none() {
            u.first_in = Some(now);
        }
        u.final_ns = Some(end_ns);
        if let Some((resumed, stopped, heard, last)) = next {
            let n = self.add(source, resumed, last);
            n.end = stopped;
            n.ended_at = stopped.and(heard);
            n.words = true;
        }
    }

    /// The final of his utterance on `source` that ended at `end_ns` is not his (another voice, a listened guest,
    /// playback, Heimdall's own voice or its echo, the wake sound): it never holds or takes a drop.
    pub(crate) fn not_his(&mut self, source: &str, end_ns: u64) {
        if let Some(u) = self.utts.iter_mut().rev().find(|u| u.source == source && u.final_ns == Some(end_ns)) {
            u.not_his = true;
        }
    }

    /// A microphone closed or lost audio: its open utterance is over, with no final.
    pub(crate) fn forget(&mut self, source: &str) {
        for u in self.utts.iter_mut().filter(|u| u.source == source && u.open()) {
            u.closed = true;
        }
    }

    /// The utterances a drop made at `at` waits on, and how, from what is known of his speech now (module docs).
    fn bound(&self, at: Instant) -> Vec<(u64, Tie)> {
        // A line not his binds nothing; a final out before the drop made its turn (or none).
        let fresh: Vec<&Utt> = self.utts.iter().filter(|u| !u.not_his && !u.out_by(at)).collect();
        let live: Vec<&Utt> = fresh
            .iter()
            .copied()
            .filter(|u| {
                u.start <= at
                    && match u.stop() {
                        None => at < u.last + SPEECH_LIMIT,
                        Some(s) => s >= at,
                    }
            })
            .collect();
        let (seed, tie) = if !live.is_empty() {
            (live, Tie::Live)
        } else {
            let just: Vec<&Utt> = fresh
                .iter()
                .copied()
                .filter(|u| !u.closed && u.start <= at && u.stop().is_some_and(|s| at <= s + END_WAIT))
                .collect();
            if !just.is_empty() {
                (just, Tie::Near)
            } else {
                (fresh.iter().copied().filter(|u| u.start > at && u.start <= at + GRACE).collect(), Tie::Near)
            }
        };
        let Some(first) = seed.iter().map(|u| u.start).min() else { return vec![] };
        let mut tied: Vec<(&Utt, Tie)> = seed.into_iter().map(|u| (u, tie)).collect();
        // The same speech on his other microphones.
        copies(&fresh, &mut tied, 0);
        // His next words: lines starting by `END_WAIT` after all of these stopped (none while one is still going),
        // with their copies. Measured from these alone: never on from a next line.
        let reach = tied.iter().try_fold(at + GRACE, |r, (u, _)| u.stop().map(|s| r.max(s + END_WAIT)));
        if let Some(reach) = reach {
            let from = tied.len();
            for &u in &fresh {
                if u.start >= first && u.start <= reach && !tied.iter().any(|(t, _)| t.key == u.key) {
                    tied.push((u, Tie::Near));
                }
            }
            copies(&fresh, &mut tied, from);
        }
        tied.into_iter().map(|(u, t)| (u.key, t)).collect()
    }

    /// The turn made from his utterance on `source` whose final ended at `end_ns` (as the listener reported it) takes
    /// every drop bound to that utterance, in the order they were dropped: one it is near only when `verified` (his
    /// voice print verified the line). A final of no utterance here takes nothing. Nothing is sent for an empty one.
    pub(crate) fn take_for_turn(&mut self, source: &str, end_ns: u64, verified: bool) -> Vec<Taken> {
        let Some(key) = self.utts.iter().rev().find(|u| u.source == source && u.final_ns == Some(end_ns)).map(|u| u.key) else {
            return vec![];
        };
        let takes: Vec<bool> = self
            .held
            .iter()
            .map(|h| !h.free && self.bound(h.at).iter().any(|&(k, tie)| k == key && (verified || tie == Tie::Live)))
            .collect();
        let (mut taken, mut kept) = (vec![], vec![]);
        for (h, take) in std::mem::take(&mut self.held).into_iter().zip(takes) {
            if take {
                taken.push(h);
            } else {
                kept.push(h);
            }
        }
        self.held = kept;
        self.prune();
        taken.sort_by_key(|h| h.at);
        taken.into_iter().map(|h| Taken { at: h.at, message: h.message.get() }).filter(|t| !blank(&t.message)).collect()
    }

    /// Drops a turn took and could not deliver (its admission failed before the agent had its words): they go alone
    /// at the next tick, once each.
    pub(crate) fn restore(&mut self, taken: Vec<Taken>) {
        for t in taken {
            self.held.push(Held { message: Body::Ready(t.message), at: t.at, free: true });
        }
    }

    /// The drops due to go alone at `now`, in the order they were dropped. `finals_pending`: a final of his is still on
    /// its way to a turn. An empty one is dropped here, never sent.
    pub(crate) fn due(&mut self, now: Instant, finals_pending: bool) -> Vec<Message> {
        for h in &mut self.held {
            h.message.poll();
        }
        let (untils, screening) = self.schedule(now, finals_pending);
        let (mut due, mut kept) = (vec![], vec![]);
        for (h, until) in std::mem::take(&mut self.held).into_iter().zip(untils) {
            if now >= until && screening.is_none_or(|s| h.at < s) {
                due.push(h);
            } else {
                kept.push(h);
            }
        }
        self.held = kept;
        self.prune();
        due.sort_by_key(|h| h.at);
        due.into_iter().map(|h| h.message.get()).filter(|m| !blank(m)).collect()
    }

    /// Each held drop's `until`, and when the earliest drop still being screened was dropped: a drop never goes ahead
    /// of one dropped before it whose message is still being screened.
    fn schedule(&self, now: Instant, finals_pending: bool) -> (Vec<Instant>, Option<Instant>) {
        let untils: Vec<Instant> = self.held.iter().map(|h| self.until(h, now, finals_pending)).collect();
        let screening = self.held.iter().zip(&untils).filter(|&(h, &u)| now < u && h.message.reserved().is_some()).map(|(h, _)| h.at).min();
        (untils, screening)
    }

    fn until(&self, h: &Held, now: Instant, finals_pending: bool) -> Instant {
        let base = if h.free { h.at } else { self.waits(h.at, now, finals_pending) };
        // A reserved drop with its message unwritten looks again every `RECHECK`, until its limit.
        match h.message.reserved() {
            Some(limit) => base.max((now + RECHECK).min(limit)),
            None => base,
        }
    }

    /// When a drop made at `at` goes alone, from what it is bound to.
    fn waits(&self, at: Instant, now: Instant, finals_pending: bool) -> Instant {
        let keys: Vec<u64> = self.bound(at).into_iter().map(|(k, _)| k).collect();
        let utts: Vec<&Utt> = self.utts.iter().filter(|u| keys.contains(&u.key)).collect();
        let Some(release) = utts.iter().map(|u| u.release()).max() else { return at + GRACE + DETECT_LAG };
        // All their finals are in, and one of his may still be on its way to a turn: wait for it, at most
        // `SPEECH_LIMIT` after the last final.
        let last_final = utts.iter().map(|u| u.final_at).collect::<Option<Vec<_>>>().and_then(|f| f.into_iter().max());
        match last_final {
            Some(f) if finals_pending && release < f + SPEECH_LIMIT => (now + RECHECK).max(release).min(f + SPEECH_LIMIT),
            _ => release,
        }
    }

    /// When the timer is next due: a drop to go alone, or a parked final to look at again.
    pub(crate) fn deadline(&self, now: Instant, finals_pending: bool) -> Option<Instant> {
        // A drop already due but held behind an earlier one still being screened goes when that one does: its own
        // past `until` would spin the timer, and the screening one's (always after `now`) wakes it.
        let (untils, screening) = self.schedule(now, finals_pending);
        let held = self.held.iter().zip(untils).filter(|&(h, u)| now < u || screening.is_none_or(|s| h.at < s)).map(|(_, u)| u).min();
        let parked = self.parked.front().map(|p| (now + RECHECK).min(p.since + PARK_LIMIT));
        held.into_iter().chain(parked).min()
    }

    /// The latest limit of the reserved drops, still unwritten at `now`, that the turn made from his utterance on
    /// `source` ending at `end_ns` would take: its final waits for them (`Pipeline::admit_or_park`). Never waits.
    pub(crate) fn awaits_reserved(&mut self, source: &str, end_ns: u64, now: Instant) -> Option<Instant> {
        for h in &mut self.held {
            h.message.poll();
        }
        let key = self.utts.iter().rev().find(|u| u.source == source && u.final_ns == Some(end_ns))?.key;
        self.held
            .iter()
            .filter(|h| !h.free)
            .filter_map(|h| {
                let limit = h.message.reserved().filter(|&l| l > now)?;
                self.bound(h.at).iter().any(|&(k, _)| k == key).then_some(limit)
            })
            .max()
    }

    /// Parks a final of his until what it waits on is written (`unpark`).
    pub(super) fn park(&mut self, final_: super::AgentFinal, now: Instant) {
        self.parked.push_back(Parked { final_, since: now });
    }

    /// Finals are parked: his next ones queue behind them.
    pub(crate) fn has_parked(&self) -> bool {
        !self.parked.is_empty()
    }

    /// The parked finals free to go on at `now`, oldest first: each, from the front, once no reserved drop it would
    /// take is unwritten, or it has waited `PARK_LIMIT`.
    pub(super) fn unpark(&mut self, now: Instant) -> Vec<super::AgentFinal> {
        let mut free = vec![];
        while let Some(p) = self.parked.front() {
            let (source, end, since) = (p.final_.source.clone(), p.final_.end, p.since);
            if now < since + PARK_LIMIT && self.awaits_reserved(&source, end, now).is_some() {
                break;
            }
            free.extend(self.parked.pop_front().map(|p| p.final_));
        }
        free
    }

    /// With no drop waiting, only open utterances can matter to the next one.
    fn prune(&mut self) {
        if self.held.is_empty() {
            self.utts.retain(Utt::open);
        }
    }

    /// Any drop waiting.
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// Drops waiting, and those of them whose reserved message is not written yet.
    #[cfg(test)]
    pub(crate) fn counts(&mut self) -> (usize, usize) {
        for h in &mut self.held {
            h.message.poll();
        }
        (self.held.len(), self.held.iter().filter(|h| h.message.reserved().is_some()).count())
    }

    /// A turn's take by a line his print verified, as messages.
    #[cfg(test)]
    fn take(&mut self, source: &str, end_ns: u64) -> Vec<Message> {
        self.take_for_turn(source, end_ns, true).into_iter().map(|t| t.message).collect()
    }
}

impl super::Pipeline {
    /// Toby dropped something onto the notch. Its moment is the island's (a file promise or a QR scan may hand it on
    /// later) and his speech is read now; its message (files read, images converted) is written on a thread of its
    /// own, so the conductor never waits on `sips` or a large screenshot.
    pub(super) fn dropped(&mut self, d: ui::drop::Dropped) -> Result<()> {
        let (kind, label) = ui::drop::summary(&d.items);
        let now = Instant::now();
        let wall_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_millis() as u64);
        let at = drop_instant(d.at_ms, wall_ms, now);
        let speaking = self.drops.is_open(at);
        let (tx, rx) = std::sync::mpsc::channel();
        let quick = crate::drops::paths_only(&d);
        let items = d.items.len();
        std::thread::Builder::new().name("notch-drop".into()).spawn(move || {
            let _ = tx.send(crate::drops::describe(&d));
        })?;
        self.drops.dropped_pending(rx, quick, at);
        self.index.evidence.event("notch_drop", "notch", &[], capture::host_now_ns(), serde_json::json!({
            "label": label, "kind": kind.tag(), "items": items, "toby_speaking": speaking,
            "handed_ms": now.saturating_duration_since(at).as_millis() as u64,
        }))?;
        Ok(())
    }

    /// When a held drop or a parked final is next due (the live loop's timer).
    pub fn drop_deadline(&self) -> Option<Instant> {
        self.drops.deadline(Instant::now(), self.drop_finals_pending())
    }

    /// The timer: parked finals whose drops are written go on to their turns, then drops nobody's words took go alone.
    /// Whoever writes a reserved drop's message nudges this too.
    pub fn drop_tick(&mut self) -> Result<()> {
        self.drop_tick_at(Instant::now())
    }

    pub(super) fn drop_tick_at(&mut self, now: Instant) -> Result<()> {
        // Each is sent even when an earlier one failed; the first failure is reported.
        let mut first = Ok(());
        for f in self.drops.unpark(now) {
            let admitted = self.give_to_agent(f);
            if first.is_ok() {
                first = admitted;
            }
        }
        // A line the phone's queue kept for a reserved drop goes on once it is written (phone_wins.rs). After the
        // parked finals: a phone copy parked here settles the Mac line it waits beside first.
        let resumed = self.phone_wins_resume();
        if first.is_ok() {
            first = resumed;
        }
        let pending = self.drop_finals_pending();
        for m in self.drops.due(now, pending) {
            let sent = self.send_drop_alone(m);
            if first.is_ok() {
                first = sent;
            }
        }
        first
    }

    /// A final of his microphones is still on its way to a turn: a command check holds it (or its events), it waits
    /// for the phone's copy (phone_wins.rs), or it is parked for a reserved drop. A drop whose words are finished waits
    /// for it (`DropHold::due`).
    fn drop_finals_pending(&self) -> bool {
        self.phone_wins_held() > 0
            || self.drops.has_parked()
            || self.command_inflight.iter().any(|(s, n)| *n > 0 && self.user_source(s))
            || self.command_deferred.iter().any(|(s, q)| self.user_source(s) && q.iter().any(|e| matches!(e, listen::ListenEvent::FinalUtterance { .. })))
    }

    /// A final of his on its way to his turn (`give_to_agent`), or parked before admission while a reserved drop its
    /// turn would take is still being screened (`DropHold::awaits_reserved`), with every later final of his behind it
    /// so his lines keep their order. Parked before anything of admission runs (the phone's copy, `heard_twice`, its
    /// label), so nothing of it runs twice; the timer admits it, the same final, once the drop is written or its wait
    /// is over (`drop_tick`), and its turn takes the drop then. Never blocks the conductor.
    pub(super) fn admit_or_park(&mut self, final_: super::AgentFinal) -> Result<()> {
        let now = Instant::now();
        if self.user_source(&final_.source) && (self.drops.has_parked() || self.drops.awaits_reserved(&final_.source, final_.end, now).is_some()) {
            let _ = self.index.evidence.event("notch_drop_park", &final_.source, std::slice::from_ref(&final_.observation.id), final_.end, serde_json::json!({"behind": self.drops.has_parked()}));
            self.drops.park(final_, now);
            return Ok(());
        }
        self.give_to_agent(final_)
    }

    /// An early send would admit this line before a reserved drop its turn would take is written, or ahead of a parked
    /// final: it waits for its final instead, which parks (`admit_or_park`).
    pub(super) fn drop_holds_early_send(&mut self, source: &str, end_ns: u64) -> bool {
        self.drops.has_parked() || self.drops.awaits_reserved(source, end_ns, Instant::now()).is_some()
    }

    /// His microphones' speech, for the drops waiting on it, each placed at its capture time.
    pub(super) fn drop_listen(&mut self, e: &listen::ListenEvent) {
        use listen::ListenEvent as E;
        let source = match e {
            E::SpeechStart { source, .. }
            | E::SpeechEnd { source, .. }
            | E::PartialTranscript { source, .. }
            | E::TranscriptSegment { source, .. }
            | E::FinalUtterance { source, .. }
            | E::SpeculativeWords { source, .. }
            | E::Discontinuity { source, .. } => source,
        };
        if !self.user_source(source) {
            return;
        }
        let now = Instant::now();
        #[cfg(test)]
        let replay = self.replay && !self.drops.live_clock;
        #[cfg(not(test))]
        let replay = self.replay;
        let host_now = capture::host_now_ns();
        let at = move |ns: u64| capture_instant(ns, host_now, now, replay);
        match e {
            E::SpeechStart { host_time_ns, .. } => self.drops.speech_start(source, at(*host_time_ns), now),
            E::SpeechEnd { host_time_ns, .. } => self.drops.speech_end(source, at(*host_time_ns), now),
            E::FinalUtterance { start_ns, end_ns, .. } => self.drops.speech_final(source, *end_ns, at(*start_ns), at(*end_ns), now),
            E::Discontinuity { .. } => self.drops.forget(source),
            E::PartialTranscript { words, .. } => self.drops.speech_continues(source, words.first().map_or(now, |w| at(w.start_ns)), now),
            E::TranscriptSegment { start_ns, .. } => self.drops.speech_continues(source, at(*start_ns), now),
            E::SpeculativeWords { .. } => {}
        }
    }

    /// Toby sent the open pull-down's composer with what he dropped onto it (30 Oct 03:00): his typed words with the
    /// drop's lines under them and its images, at once (he chose when by sending). The drop is described on its own
    /// thread as a notch drop is, and this waits for it as a turn waits for a held drop (at most `DESCRIBE_WAIT`, then
    /// by its paths alone), so the message keeps its place before anything he types next.
    pub(super) fn typed_with_drop(&mut self, text: String, d: ui::drop::Dropped) -> Result<()> {
        let (kind, label) = ui::drop::summary(&d.items);
        self.index.evidence.event("notch_drop", "notch", &[], capture::host_now_ns(), serde_json::json!({
            "label": label, "kind": kind.tag(), "items": d.items.len(), "composer": true, "typed": !text.trim().is_empty(),
        }))?;
        let (tx, rx) = std::sync::mpsc::channel();
        let quick = crate::drops::paths_only(&d);
        std::thread::Builder::new().name("composer-drop".into()).spawn(move || {
            let _ = tx.send(crate::drops::describe(&d));
        })?;
        self.send_typed_drop(&text, Body::Pending { rx, quick, limit: None }.get())
    }

    /// His typed message with a drop: one typed message with the drop's images, the path a notch drop alone takes (the
    /// relay holds and relays it the same way). His own words may change who Heimdall listens to, as typing does; the
    /// drop's never do.
    pub(super) fn send_typed_drop(&mut self, text: &str, m: Message) -> Result<()> {
        self.index.evidence.event("notch_drop_delivery", "notch", &[], capture::host_now_ns(), serde_json::json!({"label":m.label,"lines":m.lines,"images":m.images.len(),"joined":false,"typed":!text.trim().is_empty()}))?;
        self.ensure_agent()?;
        let Some(agent) = self.agent.as_ref() else { return Ok(()) };
        crate::remote::mac_turn_started_via(crate::remote::MacVia::Drop); // a drop on the notch is a turn at the Mac
        if !text.trim().is_empty() {
            self.tools.speech_policy.toby_woke(text.trim(), capture::host_now_ns());
        }
        #[cfg(test)]
        self.hooks.heimdall_drops.push(m.with_typed(text));
        agent.send(crate::bridge::Command::Dropped { text: m.with_typed(text), images: m.images, echo: None })
    }

    /// A drop on its own: Toby's typed message, through the same path as his typing, with its images.
    pub(super) fn send_drop_alone(&mut self, m: Message) -> Result<()> {
        self.index.evidence.event("notch_drop_delivery", "notch", &[], capture::host_now_ns(), serde_json::json!({"label":m.label,"lines":m.lines,"images":m.images.len(),"joined":false}))?;
        self.ensure_agent()?;
        let Some(agent) = self.agent.as_ref() else { return Ok(()) };
        #[cfg(test)]
        self.hooks.heimdall_drops.push(m.alone());
        agent.send(crate::bridge::Command::Dropped { text: m.alone(), images: m.images, echo: None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "mic:built-in";

    fn msg(label: &str) -> Message {
        Message { lines: vec![format!("- link: https://{label}")], images: vec![], label: label.into() }
    }

    /// What a redeemed QR invite or a cancelled file promise resolves to: nothing to send.
    fn nothing(label: &str) -> Message {
        Message { lines: vec![], images: vec![], label: label.into() }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn labels(m: Vec<Message>) -> Vec<String> {
        m.into_iter().map(|m| m.label).collect()
    }

    /// A final on `source` of speech from `start` to `end`, heard at `heard` (ms after `t0`); the listener's end, which
    /// the turn made from it names.
    fn fin(h: &mut DropHold, source: &str, t0: Instant, start: u64, end: u64, heard: u64) -> u64 {
        let end_ns = end * 1_000_000 + 1;
        h.speech_final(source, end_ns, t0 + ms(start), t0 + ms(end), t0 + ms(heard));
        end_ns
    }

    /// A reserved drop made at `at` (its stand-in labelled "quick"); its message is written on the sender.
    fn reserve(h: &mut DropHold, at: Instant, limit: Instant) -> std::sync::mpsc::Sender<Message> {
        let (tx, rx) = std::sync::mpsc::channel();
        h.dropped_reserved(rx, msg("quick"), at, limit);
        tx
    }

    /// Bug note 14 Dec 21:23 (the PTuBIC_1tmc link), with its measured times. Host clock: his speech started at
    /// 710292.499 s and the link was dropped at 710293.386 s (wall 21:23:34.104). The start reached the conductor 195 ms
    /// after the drop (21:23:34.299), captured 887 ms before it (the listener's pre-roll included: up to 1 s of audio
    /// before speech was detected), so the old rule (a start at or after the drop) left it to the grace timer; his
    /// partial came at :37.555 and the link went alone at :37.705, grace + lag, in the middle of his words. His speech
    /// ended at 710304.179 s, its final reached the conductor at :46.169 and the wake went at :46.524: the link belonged
    /// in that wake.
    #[test]
    fn bug_1214_2123_a_link_dropped_while_he_spoke_waits_for_his_final_and_joins_it() {
        const NS: u64 = 1_000_000;
        let drop_host = 710_293_386 * NS;
        let t0 = Instant::now() + Duration::from_secs(5); // the drop, 21:23:34.104
        let mut h = DropHold::default();
        h.dropped(msg("youtube PTuBIC_1tmc"), t0);
        assert_eq!(h.deadline(t0, false), Some(t0 + GRACE + DETECT_LAG), "nothing known of his speech yet");
        // 21:23:34.299: the start, placed where it was captured.
        let heard = t0 + ms(195);
        let started = capture_instant(710_292_499 * NS, drop_host + 195 * NS, heard, false);
        assert_eq!(started, t0 - ms(887));
        h.speech_start(A, started, heard);
        // :37.555, a partial; :37.705, where it went alone: nothing goes, then or at any time while he speaks.
        h.speech_continues(A, started, t0 + ms(3_451));
        assert!(h.due(t0 + ms(3_601), false).is_empty(), "never alone in the middle of his words");
        assert!(h.due(t0 + ms(10_000), false).is_empty());
        // :46.169, his speech's end and its final: the end placed at 710304.179 s on the capture clock.
        let final_heard = t0 + ms(12_065);
        let end_ns = 710_304_179 * NS;
        let ended = capture_instant(end_ns, drop_host + 12_065 * NS, final_heard, false);
        assert_eq!(ended, t0 + ms(10_793));
        h.speech_end(A, ended, final_heard);
        h.speech_final(A, end_ns, started, ended, final_heard);
        assert!(h.due(final_heard, false).is_empty(), "held for the turn his final makes");
        // Live at the drop: his line takes it whether or not his print verified it.
        assert_eq!(h.take_for_turn(A, end_ns, false).into_iter().map(|t| t.message.label).collect::<Vec<_>>(), ["youtube PTuBIC_1tmc"]);
        assert!(h.is_empty() && h.deadline(final_heard, false).is_none());
    }

    #[test]
    fn dropped_during_speech_joins_the_turn_at_its_end_and_never_goes_alone_meanwhile() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.dropped(msg("a"), t0 + ms(800));
        // He keeps talking well past the grace period: nothing is due.
        for k in 1..20 {
            let t = t0 + ms(800 + k * 500);
            h.speech_continues(A, t0, t);
            assert!(h.due(t, false).is_empty(), "never alone mid-speech");
        }
        h.speech_end(A, t0 + ms(10_500), t0 + ms(10_900));
        let end = fin(&mut h, A, t0, 0, 10_500, 11_000);
        assert!(h.due(t0 + ms(11_100), false).is_empty());
        assert_eq!(labels(h.take(A, end)), ["a"]);
        assert!(h.is_empty() && h.deadline(t0 + ms(11_100), false).is_none());
    }

    #[test]
    fn dropped_then_speaking_within_the_grace_joins_his_turn() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.dropped(msg("a"), t0);
        assert_eq!(h.deadline(t0, false), Some(t0 + GRACE + DETECT_LAG));
        h.speech_start(A, t0 + ms(2_400), t0 + ms(2_400));
        // Past the grace: held for his words now.
        assert!(h.due(t0 + ms(3_700), false).is_empty());
        let end = fin(&mut h, A, t0, 2_400, 6_000, 6_000);
        assert_eq!(h.take(A, end).len(), 1);
    }

    #[test]
    fn dropped_with_no_speech_goes_alone_after_the_grace_and_no_later_turn_takes_it() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.dropped(msg("a"), t0);
        assert!(h.due(t0 + GRACE + DETECT_LAG - ms(1), false).is_empty());
        assert_eq!(h.due(t0 + GRACE + DETECT_LAG, false).len(), 1);
        // Speech starting after it went is a new matter.
        h.speech_start(A, t0 + ms(3_700), t0 + ms(3_700));
        let end = fin(&mut h, A, t0, 3_700, 4_500, 4_500);
        assert!(h.take(A, end).is_empty());
    }

    #[test]
    fn a_turn_takes_only_the_drops_that_waited_on_its_speech() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.dropped(msg("during"), t0 + ms(100));
        let end = fin(&mut h, A, t0, 0, 1_000, 1_000);
        // Dropped once his final was in: that turn is made.
        h.dropped(msg("after"), t0 + ms(1_200));
        assert_eq!(labels(h.take(A, end)), ["during"]);
        assert_eq!(h.due(t0 + ms(1_200) + GRACE + DETECT_LAG, false).len(), 1, "the later drop still goes alone");
    }

    #[test]
    fn an_utterance_that_makes_no_turn_releases_its_drop_and_endless_speech_too() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.dropped(msg("echo"), t0 + ms(100));
        fin(&mut h, A, t0, 0, 900, 900);
        assert!(h.due(t0 + ms(900) + AFTER_FINAL - ms(1), false).is_empty());
        assert_eq!(h.due(t0 + ms(900) + AFTER_FINAL, false).len(), 1);
        // A speech start whose final never comes.
        h.speech_start(A, t0 + ms(5_000), t0 + ms(5_000));
        h.dropped(msg("stuck"), t0 + ms(5_100));
        assert!(h.due(t0 + ms(5_000) + SPEECH_LIMIT - ms(1), false).is_empty());
        assert_eq!(h.due(t0 + ms(5_000) + SPEECH_LIMIT, false).len(), 1);
    }

    #[test]
    fn two_microphones_close_together() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start("mic:a", t0, t0);
        h.speech_start("mic:b", t0 + ms(20), t0 + ms(20));
        h.dropped(msg("x"), t0 + ms(100));
        // mic:a's final makes no turn (the other's copy, archive-only): mic:b still hears him.
        fin(&mut h, "mic:a", t0, 0, 900, 900);
        assert!(h.due(t0 + ms(900) + AFTER_FINAL, false).is_empty());
        let b = fin(&mut h, "mic:b", t0, 20, 950, 3_500);
        assert_eq!(h.take("mic:b", b).len(), 1);
        // Either copy's turn takes it, once.
        h.speech_start("mic:a", t0 + ms(10_000), t0 + ms(10_000));
        h.speech_start("phone:live", t0 + ms(10_200), t0 + ms(10_200));
        h.dropped(msg("y"), t0 + ms(10_500));
        let a = fin(&mut h, "mic:a", t0, 10_000, 11_000, 11_000);
        let phone = fin(&mut h, "phone:live", t0, 10_200, 11_100, 11_200);
        assert_eq!(h.take("phone:live", phone).len(), 1, "the phone's copy won");
        assert!(h.take("mic:a", a).is_empty(), "never twice");
    }

    #[test]
    fn speech_again_after_a_final_that_made_no_turn_keeps_the_drop_for_his_new_words() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.dropped(msg("x"), t0 + ms(100));
        // A final that makes no turn (archive-only, a line no check verified).
        fin(&mut h, A, t0, 0, 800, 800);
        h.speech_start(A, t0 + ms(1_500), t0 + ms(1_500));
        assert!(h.due(t0 + ms(800) + AFTER_FINAL + ms(100), false).is_empty(), "never alone while he speaks again");
        let end = fin(&mut h, A, t0, 1_500, 6_000, 6_000);
        assert_eq!(h.take(A, end).len(), 1);
        // His words long after a line that made no turn are a new matter: the drop went alone before them.
        h.speech_start(A, t0 + ms(20_000), t0 + ms(20_000));
        h.dropped(msg("y"), t0 + ms(20_100));
        fin(&mut h, A, t0, 20_000, 20_800, 20_800);
        assert_eq!(h.due(t0 + ms(20_800) + AFTER_FINAL, false).len(), 1);
        h.speech_start(A, t0 + ms(30_000), t0 + ms(30_000));
        let end = fin(&mut h, A, t0, 30_000, 31_000, 31_000);
        assert!(h.take(A, end).is_empty());
    }

    /// A command check held the utterance's events back and the conductor replays them (`drain_command_events`): they
    /// start no speech of their own, and the replayed final may still make the turn that takes the drop.
    #[test]
    fn replayed_events_start_nothing_and_a_replayed_final_still_takes_its_drop() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.dropped(msg("x"), t0 + ms(100));
        h.speech_end(A, t0 + ms(800), t0 + ms(800));
        let end = fin(&mut h, A, t0, 0, 800, 800);
        h.replaying = true;
        h.speech_start(A, t0, t0 + ms(1_000));
        h.speech_continues(A, t0, t0 + ms(1_000));
        h.speech_end(A, t0 + ms(800), t0 + ms(1_000));
        h.speech_final(A, end, t0, t0 + ms(800), t0 + ms(1_000));
        h.replaying = false;
        assert!(h.due(t0 + ms(1_000) + AFTER_FINAL - ms(1), false).is_empty(), "its turn may come now");
        assert_eq!(h.take(A, end).len(), 1);
        h.dropped(msg("y"), t0 + ms(2_000));
        assert_eq!(h.deadline(t0 + ms(2_000), false), Some(t0 + ms(2_000) + GRACE + DETECT_LAG), "no speech left open by the replay");
    }

    /// A replayed final never makes its line new again: a drop made after it first came stays out of it.
    #[test]
    fn a_replayed_final_takes_no_drop_made_after_it_first_came() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        let end = fin(&mut h, A, t0, 0, 800, 900);
        h.dropped(msg("x"), t0 + ms(1_000));
        h.replaying = true;
        h.speech_final(A, end, t0, t0 + ms(800), t0 + ms(1_500));
        h.replaying = false;
        assert!(h.take(A, end).is_empty());
        assert_eq!(h.due(t0 + ms(1_000) + GRACE + DETECT_LAG, false).len(), 1);
    }

    #[test]
    fn a_cough_without_words_releases_the_drop_soon() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.speech_end(A, t0 + ms(300), t0 + ms(300));
        // No final ever comes (no words). A drop now still counts it as just finished for a moment, then goes.
        h.dropped(msg("x"), t0 + ms(500));
        assert!(h.due(t0 + ms(300) + END_WAIT - ms(1), false).is_empty());
        assert_eq!(h.due(t0 + ms(300) + END_WAIT, false).len(), 1);
        // Long after the cough, a new drop is not held for it.
        h.dropped(msg("y"), t0 + ms(10_000));
        assert_eq!(h.deadline(t0 + ms(10_000), false), Some(t0 + ms(10_000) + GRACE + DETECT_LAG));
    }

    #[test]
    fn a_start_reported_late_counts_from_when_he_started() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.dropped(msg("x"), t0);
        // He started at 2.8 s; detection reported it at 3.3 s, before the alone timer (3.6 s).
        h.speech_start(A, t0 + ms(2_800), t0 + ms(3_300));
        assert!(h.due(t0 + GRACE + DETECT_LAG, false).is_empty());
        let end = fin(&mut h, A, t0, 2_800, 5_000, 5_000);
        assert_eq!(h.take(A, end).len(), 1);
        // Speech that began before a drop and was still going holds it, however late its start is reported...
        h.dropped(msg("y"), t0 + ms(20_000));
        h.speech_start(A, t0 + ms(14_000), t0 + ms(20_100));
        assert!(h.deadline(t0 + ms(20_100), false) > Some(t0 + ms(20_000) + GRACE + DETECT_LAG));
        // ...but speech that was over before it (its stop reported late too) does not.
        h.speech_end(A, t0 + ms(15_000), t0 + ms(20_150));
        assert_eq!(h.deadline(t0 + ms(20_150), false), Some(t0 + ms(20_000) + GRACE + DETECT_LAG));
    }

    #[test]
    fn a_stale_final_never_takes_a_drop_made_during_newer_speech() {
        let t0 = Instant::now();
        // His line stopped at 1 s, its final slow; he drops during later speech (another microphone, then the same one).
        for later in ["mic:b", A] {
            let mut h = DropHold::default();
            h.speech_start(A, t0, t0);
            h.speech_continues(A, t0, t0 + ms(500));
            h.speech_end(A, t0 + ms(1_000), t0 + ms(1_000));
            h.speech_start(later, t0 + ms(6_000), t0 + ms(6_000));
            h.dropped(msg("x"), t0 + ms(7_000));
            let stale = fin(&mut h, A, t0, 0, 1_000, 8_000);
            assert!(h.take(A, stale).is_empty(), "{later}: the stale final is not the speech it was dropped in");
            assert!(h.due(t0 + ms(9_000), false).is_empty(), "{later}");
            let end = fin(&mut h, later, t0, 6_000, 9_500, 10_000);
            assert_eq!(h.take(later, end).len(), 1, "{later}");
        }
    }

    #[test]
    fn drops_in_a_pause_wait_with_the_others_for_a_late_final_and_join_in_order() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.dropped(msg("1"), t0 + ms(500));
        h.speech_continues(A, t0, t0 + ms(800));
        // He pauses: detection reports a stop while Smart Turn waits, and he drops a second link.
        h.speech_end(A, t0 + ms(1_200), t0 + ms(1_500));
        h.dropped(msg("2"), t0 + ms(1_900));
        // He goes on (the same utterance) and drops a third.
        h.speech_start(A, t0 + ms(2_400), t0 + ms(2_600));
        h.dropped(msg("3"), t0 + ms(3_000));
        h.speech_continues(A, t0, t0 + ms(4_000));
        h.speech_end(A, t0 + ms(5_000), t0 + ms(5_200));
        // A slow transcription: past END_WAIT and AFTER_FINAL nothing goes alone.
        assert!(h.due(t0 + ms(5_200) + END_WAIT + AFTER_FINAL, false).is_empty());
        let end = fin(&mut h, A, t0, 0, 5_000, 14_000);
        h.dropped(msg("4"), t0 + ms(14_100));
        assert_eq!(labels(h.take(A, end)), ["1", "2", "3"]);
        assert_eq!(labels(h.due(t0 + ms(14_100) + GRACE + DETECT_LAG, false)), ["4"]);
    }

    #[test]
    fn words_whose_final_never_comes_release_the_drop_after_the_final_wait() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.speech_continues(A, t0, t0 + ms(400));
        h.dropped(msg("x"), t0 + ms(500));
        h.speech_end(A, t0 + ms(1_000), t0 + ms(1_100));
        assert!(h.due(t0 + ms(1_100) + FINAL_WAIT - ms(1), false).is_empty());
        assert_eq!(h.due(t0 + ms(1_100) + FINAL_WAIT, false).len(), 1);
        h.speech_start(A, t0 + ms(30_000), t0 + ms(30_000));
        let end = fin(&mut h, A, t0, 30_000, 31_000, 31_000);
        assert!(h.take(A, end).is_empty(), "his next line takes nothing");
    }

    #[test]
    fn a_final_on_its_way_to_a_turn_holds_the_drop_until_it_arrives_at_most_the_speech_limit() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.dropped(msg("x"), t0 + ms(100));
        let end = fin(&mut h, A, t0, 0, 900, 900);
        // A command check holds the final, or the phone's copy is awaited: nothing goes, and the timer looks again soon.
        let later = t0 + ms(900) + AFTER_FINAL + ms(1_000);
        assert!(h.due(later, true).is_empty());
        assert_eq!(h.deadline(later, true), Some(later + RECHECK));
        assert_eq!(h.take(A, end).len(), 1);
        h.speech_start(A, t0 + ms(2_000), t0 + ms(2_000));
        h.dropped(msg("y"), t0 + ms(2_100));
        fin(&mut h, A, t0, 2_000, 2_500, 2_500);
        assert!(h.due(t0 + ms(2_500) + SPEECH_LIMIT - ms(1), true).is_empty());
        assert_eq!(h.due(t0 + ms(2_500) + SPEECH_LIMIT, true).len(), 1);
    }

    #[test]
    fn a_microphone_that_closes_ends_its_utterance_and_speech_after_a_gap_keeps_the_drop() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.forget(A);
        h.dropped(msg("x"), t0 + ms(100));
        assert_eq!(h.deadline(t0 + ms(100), false), Some(t0 + ms(100) + GRACE + DETECT_LAG));
        assert_eq!(h.due(t0 + ms(100) + GRACE + DETECT_LAG, false).len(), 1);
        h.speech_start(A, t0 + ms(10_000), t0 + ms(10_000));
        h.speech_continues(A, t0 + ms(10_000), t0 + ms(10_600));
        h.dropped(msg("y"), t0 + ms(10_500));
        h.forget(A); // an audio gap
        h.speech_start(A, t0 + ms(11_000), t0 + ms(11_000));
        let end = fin(&mut h, A, t0, 11_000, 12_000, 12_000);
        assert_eq!(h.take(A, end).len(), 1);
    }

    #[test]
    fn capture_and_island_times_are_placed_on_this_clock_when_they_can_be() {
        let now = Instant::now() + Duration::from_secs(300);
        let host = 1_000_000_000_000;
        assert_eq!(capture_instant(host - 1_500_000_000, host, now, false), now - ms(1_500));
        assert_eq!(capture_instant(host - 1_500_000_000, host, now, true), now, "a replay's clock");
        assert_eq!(capture_instant(2_000_000_000, host, now, false), now, "a test's clock, far back");
        assert_eq!(capture_instant(host + 5, host, now, false), now, "ahead of the capture clock");
        assert_eq!(drop_instant(1_700_000_000_000, 1_700_000_000_400, now), now - ms(400));
        assert_eq!(drop_instant(0, 1_700_000_000_400, now), now, "no stamp");
    }

    #[test]
    fn a_message_not_written_in_time_goes_by_its_paths() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        // Its thread ended without writing it.
        let (tx, rx) = std::sync::mpsc::channel();
        drop(tx);
        h.dropped_pending(rx, msg("quick"), t0);
        let due = h.due(t0 + GRACE + DETECT_LAG, false);
        assert_eq!(due[0].label, "quick");
        // Written in time: the full message.
        let (tx, rx) = std::sync::mpsc::channel();
        h.dropped_pending(rx, msg("quick"), t0);
        tx.send(msg("full")).unwrap();
        assert_eq!(h.due(t0 + GRACE + DETECT_LAG, false)[0].label, "full");
    }

    // ---- review 14 Dec: binding, verdicts and order ----

    /// Only the final that ended the utterance takes its drops: an end no final here had takes nothing, never the
    /// newest final in its place.
    #[test]
    fn a_turn_names_its_own_final_never_the_newest_one() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.dropped(msg("x"), t0 + ms(100));
        let end = fin(&mut h, A, t0, 0, 900, 900);
        assert!(h.take(A, end + 7).is_empty(), "a final this hold never saw");
        assert!(h.take("mic:other", end).is_empty(), "the same end on another microphone");
        assert_eq!(labels(h.take(A, end)), ["x"]);
    }

    /// His next words are measured from the speech the drop was bound to, never chained on: a line that only followed
    /// a next line within `END_WAIT` is unrelated.
    #[test]
    fn next_words_reach_from_the_first_line_and_are_never_chained_on() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.dropped(msg("x"), t0 + ms(100));
        fin(&mut h, A, t0, 0, 800, 800); // no turn
        // Within END_WAIT of the first line: his next words. They make no turn either.
        h.speech_start(A, t0 + ms(4_000), t0 + ms(4_000));
        fin(&mut h, A, t0, 4_000, 4_600, 4_600);
        // Within END_WAIT of that line, but not of the first: unrelated.
        h.speech_start(A, t0 + ms(6_000), t0 + ms(6_000));
        let third = fin(&mut h, A, t0, 6_000, 6_800, 6_800);
        assert!(h.take(A, third).is_empty(), "never chained on from a next line");
        assert_eq!(h.due(t0 + ms(4_600) + AFTER_FINAL, false).len(), 1, "alone once the lines it waited on are over");
    }

    /// Review 14 Dec: a guest talking on his microphone as he dropped holds nothing, and a short line after it that no
    /// check verified (too short, no verdict) is not his request: the drop goes alone.
    #[test]
    fn a_guests_line_holds_no_drop_and_an_unverified_line_after_it_never_takes_it() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.dropped(msg("x"), t0 + ms(500));
        let guest = fin(&mut h, A, t0, 0, 2_000, 2_000);
        h.not_his(A, guest);
        assert!(h.take(A, guest).is_empty());
        assert_eq!(h.deadline(t0 + ms(2_000), false), Some(t0 + ms(500) + GRACE + DETECT_LAG), "as if nobody had spoken");
        h.speech_start("mic:b", t0 + ms(2_200), t0 + ms(2_200));
        let short = fin(&mut h, "mic:b", t0, 2_200, 2_500, 2_600);
        assert!(h.take_for_turn("mic:b", short, false).is_empty(), "an unverified line never takes a drop made before it");
        assert!(h.due(t0 + ms(2_600) + AFTER_FINAL - ms(1), false).is_empty());
        assert_eq!(labels(h.due(t0 + ms(2_600) + AFTER_FINAL, false)), ["x"]);
    }

    #[test]
    fn an_unverified_line_takes_a_drop_made_while_it_was_said_and_only_a_verified_one_a_drop_made_before_it() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        // Dropped as he said it: his hands made it his request.
        h.speech_start(A, t0, t0);
        h.dropped(msg("live"), t0 + ms(300));
        let e = fin(&mut h, A, t0, 0, 1_000, 1_000);
        assert_eq!(h.take_for_turn(A, e, false).into_iter().map(|t| t.message.label).collect::<Vec<_>>(), ["live"]);
        // Dropped before he spoke: a line nobody verified declines it, his verified next words take it.
        h.dropped(msg("near"), t0 + ms(5_000));
        h.speech_start(A, t0 + ms(5_500), t0 + ms(5_500));
        let u = fin(&mut h, A, t0, 5_500, 6_000, 6_000);
        assert!(h.take_for_turn(A, u, false).is_empty());
        h.speech_start(A, t0 + ms(7_000), t0 + ms(7_000));
        let v = fin(&mut h, A, t0, 7_000, 8_000, 8_000);
        assert_eq!(h.take_for_turn(A, v, true).into_iter().map(|t| t.message.label).collect::<Vec<_>>(), ["near"]);
    }

    /// Review 14 Dec: Heimdall's own voice (or its echo) on his microphone as he dropped is not his speech: the drop
    /// waits the grace as if nobody had spoken, and his words in it take it.
    #[test]
    fn heimdalls_own_voice_holds_no_drop() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.dropped(msg("x"), t0 + ms(200));
        let echo = fin(&mut h, A, t0, 0, 900, 900);
        h.not_his(A, echo);
        assert_eq!(h.deadline(t0 + ms(900), false), Some(t0 + ms(200) + GRACE + DETECT_LAG));
        h.speech_start(A, t0 + ms(2_000), t0 + ms(2_000));
        let his = fin(&mut h, A, t0, 2_000, 3_000, 3_000);
        assert_eq!(labels(h.take(A, his)), ["x"]);
    }

    /// Review 14 Dec: his line stopped; the listener's final for it was out (`FINALIZE_BY` after its stop) before he
    /// dropped during newer words on the same microphone, but reached the conductor after the drop and before those
    /// words' start (a command check, a busy conductor). The delayed final takes nothing; his newer words do.
    #[test]
    fn a_final_out_before_the_drop_but_handled_after_it_leaves_it_to_his_newer_words() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.speech_continues(A, t0, t0 + ms(300));
        h.speech_end(A, t0 + ms(500), t0 + ms(800));
        h.dropped(msg("x"), t0 + ms(3_200));
        let first = fin(&mut h, A, t0, 0, 500, 3_400);
        assert!(h.take(A, first).is_empty(), "a delay never moves a drop onto an earlier line");
        // His newer words, captured at 2.9 s (pre-roll included), reported after that final.
        h.speech_start(A, t0 + ms(2_900), t0 + ms(3_450));
        assert!(h.due(t0 + ms(3_200) + GRACE + DETECT_LAG, false).is_empty(), "held for them");
        let second = fin(&mut h, A, t0, 2_900, 6_000, 6_500);
        assert_eq!(labels(h.take(A, second)), ["x"]);
    }

    /// ...while a drop soon after his line, before its final could be out, still joins that line when its final
    /// arrives late: no join is lost to the rule above.
    #[test]
    fn a_drop_soon_after_his_line_still_joins_its_late_final() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.speech_continues(A, t0, t0 + ms(300));
        h.speech_end(A, t0 + ms(500), t0 + ms(700));
        h.dropped(msg("x"), t0 + ms(1_500));
        let end = fin(&mut h, A, t0, 0, 500, 2_200);
        assert_eq!(labels(h.take(A, end)), ["x"]);
    }

    /// His speech went on 2.2 s after a stop: this hold took it for a pause in one line, the listener ended the first
    /// line at the stop. That final hands the speech after it to an utterance of its own, which keeps the drop.
    #[test]
    fn a_final_that_ends_before_his_speech_went_on_leaves_the_rest_its_own_utterance() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.speech_continues(A, t0, t0 + ms(500));
        h.speech_end(A, t0 + ms(1_000), t0 + ms(1_300));
        h.speech_start(A, t0 + ms(3_200), t0 + ms(3_300));
        h.dropped(msg("x"), t0 + ms(3_600));
        let first = fin(&mut h, A, t0, 0, 1_000, 3_800);
        assert!(h.take(A, first).is_empty());
        assert!(h.due(t0 + ms(3_600) + GRACE + DETECT_LAG, false).is_empty(), "held for his words that went on");
        let second = fin(&mut h, A, t0, 3_200, 7_000, 7_500);
        assert_eq!(labels(h.take(A, second)), ["x"]);
    }

    /// Drops go in the order he dropped them (the island's moment), whatever order they were handed on in.
    #[test]
    fn drops_go_in_the_order_they_were_dropped() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.dropped(msg("second"), t0 + ms(600));
        h.dropped(msg("first"), t0 + ms(300)); // a QR scan handed it on later
        let end = fin(&mut h, A, t0, 0, 1_000, 1_000);
        assert_eq!(labels(h.take(A, end)), ["first", "second"]);
        h.dropped(msg("b"), t0 + ms(20_000));
        h.dropped(msg("a"), t0 + ms(19_000));
        assert_eq!(labels(h.due(t0 + ms(20_000) + GRACE + DETECT_LAG, false)), ["a", "b"]);
    }

    /// A drop with nothing in it (a redeemed QR invite, a cancelled promise) is never sent: not with his turn, not alone.
    #[test]
    fn an_empty_drop_is_never_sent() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.dropped(nothing("qr invite"), t0 + ms(100));
        h.dropped(msg("x"), t0 + ms(200));
        let end = fin(&mut h, A, t0, 0, 1_000, 1_000);
        assert_eq!(labels(h.take(A, end)), ["x"]);
        h.dropped(nothing("cancelled"), t0 + ms(5_000));
        assert!(h.due(t0 + ms(5_000) + GRACE + DETECT_LAG, false).is_empty());
        assert!(h.is_empty());
    }

    /// A turn that could not reach the agent gives its drops back: they go alone at once, and no turn takes them again.
    #[test]
    fn drops_given_back_go_alone_once() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        h.dropped(msg("x"), t0 + ms(100));
        let end = fin(&mut h, A, t0, 0, 1_000, 1_000);
        let taken = h.take_for_turn(A, end, true);
        h.restore(taken);
        assert!(h.take(A, end).is_empty(), "never taken twice");
        assert_eq!(labels(h.due(t0 + ms(1_000), false)), ["x"]);
        assert!(h.is_empty() && h.due(t0 + ms(60_000), false).is_empty());
    }

    // ---- reserved drops (a file promise, a QR screening) ----

    #[test]
    fn a_reserved_drop_never_goes_alone_before_its_message_is_written_and_goes_once_it_is() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        let tx = reserve(&mut h, t0, t0 + ms(12_000));
        let grace = t0 + GRACE + DETECT_LAG;
        assert!(h.due(grace, false).is_empty(), "never alone before it is written");
        assert_eq!(h.deadline(grace, false), Some(grace + RECHECK), "the timer looks again");
        tx.send(msg("screened")).unwrap();
        assert_eq!(labels(h.due(grace + RECHECK, false)), ["screened"]);
        assert!(h.is_empty());
    }

    #[test]
    fn a_reserved_drop_resolves_to_nothing_its_stand_in_or_its_limit() {
        let t0 = Instant::now();
        let grace = t0 + GRACE + DETECT_LAG;
        // Nothing to send (a redeemed invite): never sent.
        let mut h = DropHold::default();
        reserve(&mut h, t0, t0 + ms(12_000)).send(nothing("invite")).unwrap();
        assert!(h.due(grace, false).is_empty() && h.is_empty());
        // Its writer ended without writing: its stand-in.
        let mut h = DropHold::default();
        drop(reserve(&mut h, t0, t0 + ms(12_000)));
        assert_eq!(labels(h.due(grace, false)), ["quick"]);
        // Never written: its stand-in at its limit, not before.
        let mut h = DropHold::default();
        let _tx = reserve(&mut h, t0, t0 + ms(5_000));
        assert!(h.due(t0 + ms(4_999), false).is_empty());
        assert_eq!(h.deadline(t0 + ms(4_900), false), Some(t0 + ms(5_000)));
        assert_eq!(labels(h.due(t0 + ms(5_000), false)), ["quick"]);
        // A limit past `RESERVE_LIMIT` is cut to it.
        let mut h = DropHold::default();
        let _tx = reserve(&mut h, t0, t0 + Duration::from_secs(600));
        assert_eq!(labels(h.due(t0 + RESERVE_LIMIT, false)), ["quick"]);
    }

    #[test]
    fn reserved_drops_written_out_of_order_go_in_the_order_they_were_dropped() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        let first = reserve(&mut h, t0 + ms(100), t0 + ms(12_000));
        let second = reserve(&mut h, t0 + ms(200), t0 + ms(12_000));
        second.send(msg("b")).unwrap();
        assert!(h.due(t0 + ms(200) + GRACE + DETECT_LAG, false).is_empty(), "the second never goes ahead of the first");
        first.send(msg("a")).unwrap();
        assert_eq!(labels(h.due(t0 + ms(200) + GRACE + DETECT_LAG + RECHECK, false)), ["a", "b"]);
    }

    /// A ready drop held behind an earlier reserved one never sets the timer in the past (the live loop would spin): it
    /// sleeps until the earlier one is looked at again, and both go in the order they were dropped, written or expired.
    #[test]
    fn a_drop_held_behind_a_reserved_one_never_sets_the_timer_in_the_past() {
        // Ticks the timer as the live loop does, checking each deadline is ahead of the tick; what went, and when.
        type Write = Option<(Instant, std::sync::mpsc::Sender<Message>)>;
        fn run(h: &mut DropHold, mut now: Instant, mut write_at: Write) -> (Vec<String>, Instant) {
            let mut went = vec![];
            for _ in 0..1_000 {
                if write_at.as_ref().is_some_and(|(at, _)| now >= *at) {
                    write_at.take().unwrap().1.send(msg("a")).unwrap();
                }
                went.extend(labels(h.due(now, false)));
                if h.is_empty() {
                    return (went, now);
                }
                let next = h.deadline(now, false).expect("a drop is held");
                assert!(next > now, "deadline {:?} not after now", next - now);
                now = next;
            }
            panic!("never delivered");
        }
        let t0 = Instant::now();
        let ready = t0 + ms(200) + GRACE + DETECT_LAG;
        // Written: both go once the first is, in order.
        let mut h = DropHold::default();
        let first = reserve(&mut h, t0 + ms(100), t0 + ms(12_000));
        h.dropped(msg("b"), t0 + ms(200));
        assert!(h.due(ready, false).is_empty());
        assert_eq!(h.deadline(ready, false), Some(ready + RECHECK), "the earlier one's next look, never the past");
        let (went, at) = run(&mut h, ready, Some((ready + ms(1_000), first)));
        assert_eq!(went, ["a", "b"]);
        assert!(at < ready + ms(1_000) + RECHECK * 2);
        // Never written: both go at its limit, its stand-in first.
        let mut h = DropHold::default();
        let _first = reserve(&mut h, t0 + ms(100), t0 + ms(5_000));
        h.dropped(msg("b"), t0 + ms(200));
        let (went, at) = run(&mut h, ready, None);
        assert_eq!(went, ["quick", "b"]);
        assert_eq!(at, t0 + ms(5_000));
        // The out-of-order case: the second written first waits without spinning.
        let mut h = DropHold::default();
        let first = reserve(&mut h, t0 + ms(100), t0 + ms(12_000));
        let second = reserve(&mut h, t0 + ms(200), t0 + ms(12_000));
        second.send(msg("b")).unwrap();
        assert!(h.due(ready, false).is_empty());
        assert!(h.deadline(ready, false).is_some_and(|d| d > ready));
        let (went, _) = run(&mut h, ready, Some((ready + ms(600), first)));
        assert_eq!(went, ["a", "b"]);
    }

    /// The final of a line that would take a reserved drop waits for it (`awaits_reserved`, `admit_or_park`); once it
    /// is written, the turn takes it at once, never waiting on the conductor.
    #[test]
    fn a_final_awaits_a_reserved_drop_its_turn_would_take_until_it_is_written() {
        let t0 = Instant::now();
        let mut h = DropHold::default();
        h.speech_start(A, t0, t0);
        let tx = reserve(&mut h, t0 + ms(100), t0 + ms(12_000));
        let end = fin(&mut h, A, t0, 0, 1_000, 1_000);
        assert_eq!(h.awaits_reserved(A, end, t0 + ms(1_000)), Some(t0 + ms(12_000)));
        assert_eq!(h.awaits_reserved(A, end + 7, t0 + ms(1_000)), None, "another line");
        assert_eq!(h.awaits_reserved(A, end, t0 + ms(12_000)), None, "its limit passed");
        tx.send(msg("screened")).unwrap();
        assert_eq!(h.awaits_reserved(A, end, t0 + ms(1_000)), None, "written");
        assert_eq!(labels(h.take(A, end)), ["screened"]);
        // Taken before it was written (a phone copy released): its stand-in at once, never a wait.
        h.speech_start(A, t0 + ms(20_000), t0 + ms(20_000));
        let _tx = reserve(&mut h, t0 + ms(20_100), t0 + ms(32_000));
        let end = fin(&mut h, A, t0, 20_000, 21_000, 21_000);
        let began = Instant::now();
        assert_eq!(labels(h.take(A, end)), ["quick"]);
        assert!(began.elapsed() < ms(500), "a reserved drop is never waited on");
    }
}
