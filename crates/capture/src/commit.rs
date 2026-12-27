//! The archive commit off the listen path (bug note 2026-10-27T16-57-38).
//!
//! Capture's intake thread resamples every source for listen and hands the native PCM to the archive. A commit waits
//! for the store's writer (heimdall_archive::live), which waits out another process holding the lock (27 Oct: up to
//! 60 s behind a compaction step). When the intake thread itself
//! committed, listen heard nothing for as long as the lock was held: on 27 Oct the Shure looked silent for 16 s four
//! times, the stall ladder restarted capture (which could not help: the lock was still held), then listening, then
//! relaunched Heimdall. Now the intake thread only queues archive work here, in order, and a committer thread owns
//! the sink: listen keeps hearing every source while a commit waits, and the archive still gets every sample once the
//! lock frees.
use crate::{ArchiveSink, NativeFormat, SourceId, SourceInfo};
use anyhow::Result;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
};
#[cfg(test)]
use std::sync::atomic::AtomicUsize;

enum Op {
    Add(SourceInfo, u64),
    Remove(SourceId, u64),
    Gap(Option<SourceId>, u64, String),
    Append(SourceId, u64, NativeFormat, Vec<f32>, bool),
    Flush,
}

/// Bound queued PCM samples before waking a deadline-sleeping committer early (~1 MiB).
const WAKE_SAMPLES: usize = 256 * 1024;

struct QueueState {
    ops: Vec<Op>,
    queued_samples: usize,
    closed: bool,
    /// True while `commit()` is sleeping for a non-zero `sink.commit_wait()` deadline.
    /// Pure `Op::Append` batches below `WAKE_SAMPLES` coalesce here without waking the thread every 10.7 ms.
    sleeping_for_deadline: bool,
    /// Set by any control/lifecycle op (`Add`, `Remove`, `Gap`, `Flush`) or `close` to wake immediately.
    urgent: bool,
}

/// An `ArchiveSink` that never waits on the archive: each call queues its work for the committer thread and returns.
/// The committer's first error is returned by the next call (and by `close`), so a failing archive still stops capture
/// as it did when the intake thread committed. A held write lock is not a failure: the work stays queued and buffered
/// and commits once the lock is free.
pub(crate) struct Committer {
    queue: Arc<(Mutex<QueueState>, Condvar)>,
    join: Option<JoinHandle<()>>,
    has_error: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    #[cfg(test)]
    wakes: Arc<AtomicUsize>,
}

impl Committer {
    pub(crate) fn start(sink: Box<dyn ArchiveSink>) -> Result<Self> {
        let queue = Arc::new((
            Mutex::new(QueueState {
                ops: Vec::new(),
                queued_samples: 0,
                closed: false,
                sleeping_for_deadline: false,
                urgent: false,
            }),
            Condvar::new(),
        ));
        let worker_queue = queue.clone();
        let has_error = Arc::new(AtomicBool::new(false));
        let worker_has_error = has_error.clone();
        let error = Arc::new(Mutex::new(None));
        let failed = error.clone();
        let join = thread::Builder::new()
            .name("heimdall-archive-commit".into())
            .spawn(move || commit(sink, worker_queue, worker_has_error, failed))?;
        Ok(Self {
            queue,
            join: Some(join),
            has_error,
            error,
            #[cfg(test)]
            wakes: Arc::new(AtomicUsize::new(0)),
        })
    }
    #[cfg(test)]
    fn wakes(&self) -> usize {
        self.wakes.load(Ordering::Relaxed)
    }
    fn send(&self, op: Op, urgent: bool) -> Result<()> {
        if self.has_error.load(Ordering::Acquire) {
            if let Some(e) = self.error.lock().unwrap().as_ref() {
                anyhow::bail!("{e}");
            }
        }
        let mut state = self.queue.0.lock().unwrap();
        anyhow::ensure!(!state.closed, "archive committer stopped");
        if let Op::Append(_, _, _, ref samples, _) = op {
            state.queued_samples += samples.len();
        }
        state.ops.push(op);
        if urgent {
            state.urgent = true;
        }
        if urgent || !state.sleeping_for_deadline || state.queued_samples >= WAKE_SAMPLES {
            #[cfg(test)]
            self.wakes.fetch_add(1, Ordering::Relaxed);
            self.queue.1.notify_one();
        }
        Ok(())
    }
}

fn handle_result(
    result: Result<()>,
    behind: &mut Option<std::time::Instant>,
    has_error: &AtomicBool,
    failed: &Mutex<Option<String>>,
) -> bool {
    match result {
        Ok(()) => {
            if let Some(at) = behind.take() {
                eprintln!(
                    "Capture's archive caught up: {:.1} s behind the held lock",
                    at.elapsed().as_secs_f64()
                );
            }
            true
        }
        // The archive's write lock held past the sink's wait: everything stays buffered in order and the next
        // commit tick tries again (31 Oct 22:22:31: this stopped capture, and with it Listening).
        Err(e) if heimdall_archive::embedding::database_busy(&e) => {
            if behind.is_none() {
                eprintln!("Capture's archive waits for the lock: audio kept in order until it is free");
                *behind = Some(std::time::Instant::now());
            }
            true
        }
        Err(e) => {
            *failed.lock().unwrap() = Some(format!("{e:#}"));
            has_error.store(true, Ordering::Release);
            false
        }
    }
}

fn commit(
    mut sink: Box<dyn ArchiveSink>,
    queue: Arc<(Mutex<QueueState>, Condvar)>,
    has_error: Arc<AtomicBool>,
    failed: Arc<Mutex<Option<String>>>,
) {
    let mut behind: Option<std::time::Instant> = None;
    let mut batch: Vec<Op> = Vec::new();
    loop {
        let closed = {
            let mut state = queue.0.lock().unwrap();
            if state.ops.is_empty() && !state.closed {
                // Idle: the sink's own commit clock (about once a second) still commits what it buffered.
                match sink.commit_wait() {
                    Some(wait) if wait.is_zero() => {
                        drop(state);
                        if !handle_result(sink.flush(), &mut behind, &has_error, &failed) {
                            return;
                        }
                        continue;
                    }
                    Some(wait) => {
                        let deadline = std::time::Instant::now() + wait;
                        state.sleeping_for_deadline = true;
                        while !state.closed && !state.urgent && state.queued_samples < WAKE_SAMPLES {
                            let Some(left) = deadline
                                .checked_duration_since(std::time::Instant::now())
                                .filter(|d| !d.is_zero())
                            else {
                                break;
                            };
                            let (guard, _) = queue.1.wait_timeout(state, left).unwrap();
                            state = guard;
                        }
                        state.sleeping_for_deadline = false;
                        state.urgent = false;
                    }
                    None => {
                        while state.ops.is_empty() && !state.closed {
                            state = queue.1.wait(state).unwrap();
                        }
                        state.urgent = false;
                    }
                }
            } else {
                state.urgent = false;
            }
            batch.clear();
            std::mem::swap(&mut batch, &mut state.ops);
            state.queued_samples = 0;
            state.closed
        };
        if batch.is_empty() {
            if closed {
                break;
            }
            if sink.commit_wait().is_some_and(|w| w.is_zero())
                && !handle_result(sink.flush(), &mut behind, &has_error, &failed)
            {
                return;
            }
            continue;
        }
        let mut pending_append = false;
        for op in batch.drain(..) {
            let result = match op {
                Op::Add(info, ns) => {
                    pending_append = false;
                    sink.add_source(&info, ns)
                }
                Op::Remove(id, ns) => {
                    pending_append = false;
                    sink.remove_source(&id, ns)
                }
                Op::Gap(id, ns, detail) => {
                    pending_append = false;
                    sink.gap(id.as_ref(), ns, &detail)
                }
                Op::Append(id, ns, format, samples, discontinuity) => {
                    pending_append = true;
                    sink.append_buffered(&id, ns, format, &samples, discontinuity)
                }
                Op::Flush => {
                    pending_append = false;
                    sink.flush()
                }
            };
            if !handle_result(result, &mut behind, &has_error, &failed) {
                return;
            }
        }
        if pending_append && !handle_result(sink.maybe_flush(), &mut behind, &has_error, &failed) {
            return;
        }
        if closed {
            break;
        }
    }
    // The last commit waits out a held lock for a bounded time (the thread may outlive the capture's stop; Quit
    // settles it).
    let until = std::time::Instant::now() + FINAL_WAIT;
    loop {
        match sink.flush() {
            Ok(()) => return,
            Err(e) if heimdall_archive::embedding::database_busy(&e) && std::time::Instant::now() < until => {
                thread::sleep(std::time::Duration::from_millis(500));
            }
            Err(e) => {
                *failed.lock().unwrap() = Some(format!("{e:#}"));
                has_error.store(true, Ordering::Release);
                return;
            }
        }
    }
}
/// How long a stopping capture's last commit waits for a held archive lock, beyond the sink's own wait.
const FINAL_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

impl ArchiveSink for Committer {
    fn add_source(&mut self, info: &SourceInfo, ns: u64) -> Result<()> {
        self.send(Op::Add(info.clone(), ns), true)
    }
    fn remove_source(&mut self, id: &SourceId, ns: u64) -> Result<()> {
        self.send(Op::Remove(id.clone(), ns), true)
    }
    fn gap(&mut self, id: Option<&SourceId>, ns: u64, detail: &str) -> Result<()> {
        self.send(Op::Gap(id.cloned(), ns, detail.into()), true)
    }
    fn append(&mut self, id: &SourceId, ns: u64, format: NativeFormat, samples: &[f32], discontinuity: bool) -> Result<()> {
        self.send(Op::Append(id.clone(), ns, format, samples.to_vec(), discontinuity), false)
    }
    fn append_owned(&mut self, id: &SourceId, ns: u64, format: NativeFormat, samples: Vec<f32>, discontinuity: bool) -> Result<()> {
        self.send(Op::Append(id.clone(), ns, format, samples, discontinuity), false)
    }
    fn flush(&mut self) -> Result<()> {
        self.send(Op::Flush, true)
    }
    /// The committer keeps the commit clock.
    fn commit_wait(&self) -> Option<std::time::Duration> {
        None
    }
    /// Waits for everything queued to commit (a capture stop: `Pipeline::close` bounds that wait for the live loop).
    fn close(&mut self) -> Result<()> {
        {
            let mut state = self.queue.0.lock().unwrap();
            state.closed = true;
            state.urgent = true;
            self.queue.1.notify_one();
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        match self.error.lock().unwrap().as_ref() {
            Some(e) => anyhow::bail!("{e}"),
            None => Ok(()),
        }
    }
}

impl Drop for Committer {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SourceInfo, SourceKind};
    /// A sink whose flushes find the lock held `busy` times, then commit; it counts what it was given.
    struct Locked {
        busy: Arc<Mutex<usize>>,
        appended: Arc<Mutex<usize>>,
        flushed: Arc<Mutex<usize>>,
    }
    fn locked() -> anyhow::Error {
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY), Some("database is locked".into())).into()
    }
    impl ArchiveSink for Locked {
        fn add_source(&mut self, _: &SourceInfo, _: u64) -> Result<()> { Ok(()) }
        fn remove_source(&mut self, _: &SourceId, _: u64) -> Result<()> { Ok(()) }
        fn gap(&mut self, _: Option<&SourceId>, _: u64, _: &str) -> Result<()> { Ok(()) }
        fn append(&mut self, _: &SourceId, _: u64, _: NativeFormat, _: &[f32], _: bool) -> Result<()> {
            *self.appended.lock().unwrap() += 1;
            Ok(())
        }
        fn flush(&mut self) -> Result<()> {
            let mut busy = self.busy.lock().unwrap();
            if *busy > 0 {
                *busy -= 1;
                return Err(locked());
            }
            *self.flushed.lock().unwrap() += 1;
            Ok(())
        }
        fn commit_wait(&self) -> Option<std::time::Duration> { None }
    }
    /// 31 Oct 22:22:31: "archive pipeline stopped: database is locked" ended capture, and Listening with it.
    #[test]
    fn a_held_lock_never_stops_capture_and_the_audio_commits_after_it() {
        let (busy, appended, flushed) = (Arc::new(Mutex::new(3)), Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
        let mut c = Committer::start(Box::new(Locked { busy: busy.clone(), appended: appended.clone(), flushed: flushed.clone() })).unwrap();
        let format = NativeFormat { sample_rate: 16000, channels: 1 };
        let id = SourceInfo::new(SourceKind::InputDevice { name: "Synthetic".into(), uid: "held".into() }, format, 1).id;
        for i in 0..4 {
            c.append(&id, i, format, &[0.1; 16], false).unwrap();
            c.flush().unwrap();
        }
        c.close().unwrap();
        assert_eq!(*appended.lock().unwrap(), 4);
        assert_eq!(*busy.lock().unwrap(), 0, "three flushes found the lock held");
        assert!(*flushed.lock().unwrap() >= 1, "and a later one committed");
    }

    struct TimedSink {
        window: std::time::Duration,
        pending: usize,
        last_commit: std::time::Instant,
        received: Arc<Mutex<Vec<(u64, Vec<f32>)>>>,
        flushes: Arc<Mutex<usize>>,
    }
    impl ArchiveSink for TimedSink {
        fn add_source(&mut self, _: &SourceInfo, _: u64) -> Result<()> { Ok(()) }
        fn remove_source(&mut self, _: &SourceId, _: u64) -> Result<()> { Ok(()) }
        fn gap(&mut self, _: Option<&SourceId>, _: u64, _: &str) -> Result<()> { Ok(()) }
        fn append(&mut self, id: &SourceId, ns: u64, format: NativeFormat, samples: &[f32], discontinuity: bool) -> Result<()> {
            self.append_buffered(id, ns, format, samples, discontinuity)?;
            self.maybe_flush()
        }
        fn append_buffered(&mut self, _: &SourceId, ns: u64, _: NativeFormat, samples: &[f32], _: bool) -> Result<()> {
            self.received.lock().unwrap().push((ns, samples.to_vec()));
            self.pending += 1;
            Ok(())
        }
        fn maybe_flush(&mut self) -> Result<()> {
            if self.pending > 0 && self.last_commit.elapsed() >= self.window {
                self.flush()?;
            }
            Ok(())
        }
        fn flush(&mut self) -> Result<()> {
            if self.pending > 0 {
                *self.flushes.lock().unwrap() += 1;
                self.pending = 0;
            }
            self.last_commit = std::time::Instant::now();
            Ok(())
        }
        fn commit_wait(&self) -> Option<std::time::Duration> {
            (self.pending > 0).then(|| self.window.saturating_sub(self.last_commit.elapsed()))
        }
    }

    #[test]
    fn deadline_coalesced_committer_reduces_wakeups_with_exact_order_and_immediate_close() {
        let received = Arc::new(Mutex::new(Vec::new()));
        let flushes = Arc::new(Mutex::new(0));
        let sink = TimedSink {
            window: std::time::Duration::from_millis(120),
            pending: 0,
            last_commit: std::time::Instant::now(),
            received: received.clone(),
            flushes: flushes.clone(),
        };
        let mut c = Committer::start(Box::new(sink)).unwrap();
        let format = NativeFormat { sample_rate: 48000, channels: 2 };
        let id = SourceInfo::new(SourceKind::InputDevice { name: "Synthetic".into(), uid: "coalesce".into() }, format, 1).id;
        // First packet arms the 120 ms deadline; allow the worker thread to enter wait_timeout.
        c.append_owned(&id, 0, format, vec![0.0; 128], false).unwrap();
        thread::sleep(std::time::Duration::from_millis(20));
        // 100 more callbacks arrive inside the deadline window without waking the committer thread.
        for i in 1..=100u64 {
            c.append_owned(&id, i, format, vec![i as f32; 128], false).unwrap();
        }
        let wakes_for_101_appends = c.wakes();
        assert!(wakes_for_101_appends <= 2, "baseline channel woke 101 times; deadline coalescing woke {wakes_for_101_appends}");
        // Wait for the deadline flush, then verify close() flushes and preserves exact FIFO order/payloads.
        thread::sleep(std::time::Duration::from_millis(160));
        c.close().unwrap();
        let got = received.lock().unwrap();
        assert_eq!(got.len(), 101, "every callback preserved");
        for (i, (ns, samples)) in got.iter().enumerate() {
            assert_eq!(*ns, i as u64, "exact FIFO order");
            assert_eq!(samples.len(), 128);
            assert_eq!(samples[0], i as f32);
        }
        assert!(*flushes.lock().unwrap() >= 1, "deadline committed all buffered audio");
    }
}
