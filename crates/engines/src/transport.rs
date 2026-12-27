//! Bounded v1 NDJSON process transport for external Heimdall engine packages.
//!
//! Each active external package runs as a single local child process in its own
//! process group with a scrubbed environment, private stdin/stdout NDJSON pipes,
//! a bounded stderr drainer, and dedicated reader/writer threads so request
//! deadlines and cancellation hold even when the child stops reading stdin.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{Map, Value};

use crate::Capability;

/// Wire protocol version implemented by this transport.
pub(crate) const PROTOCOL_VERSION: u64 = 1;

/// Maximum serialized byte length of a single NDJSON frame (excluding `\n`).
/// 4 MiB fits streamed PCM chunks while keeping memory strictly bounded.
pub(crate) const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Maximum byte length of a frame `id`.
const MAX_ID_BYTES: usize = 64;

/// Default deadline for the initial `hello` -> `ready` handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Bounded write deadline for a best-effort `cancel` frame before force-killing.
const CANCEL_WRITE_TIMEOUT: Duration = Duration::from_millis(50);

/// Brief wait for clean exit on stdin EOF before sending SIGTERM.
const EOF_EXIT_GRACE: Duration = Duration::from_millis(50);

/// Grace period after SIGTERM before SIGKILL on graceful shutdown.
const SIGTERM_GRACE: Duration = Duration::from_millis(150);

/// Poll quantum for checking cancellation and deadlines during pipe waits.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Bounded capacity of outbound writer queue.
const WRITER_QUEUE_CAP: usize = 4;

/// Bounded capacity of inbound reader queue.
const READER_QUEUE_CAP: usize = 16;

/// Maximum `chunk` frames allowed for a single request.
const MAX_CHUNKS_PER_REQUEST: usize = 4096;

/// Maximum stale frames from previously cancelled requests drained during a request.
const MAX_STALE_FRAMES_PER_REQUEST: usize = 64;

/// Maximum unacknowledged cancelled request IDs tracked simultaneously.
const MAX_TRACKED_CANCELLED_IDS: usize = 16;

/// Maximum stderr bytes retained for bounded diagnostics.
const MAX_STDERR_BYTES: usize = 2048;

/// Maximum sanitized characters kept from an engine error or stderr snippet.
const MAX_ERROR_TEXT_CHARS: usize = 256;

/// Fixed minimal `PATH` passed to engine processes after `env_clear`.
const SCRUBBED_PATH: &str = "/usr/bin:/bin";

/// Running v1 NDJSON process session for a single external engine package.
pub struct Session {
    cap: Capability,
    child: Child,
    pid: u32,
    reaped: bool,
    dead: bool,
    next_req_id: u64,
    cancelled_ids: HashMap<String, u64>,
    write_tx: Option<SyncSender<WriteCmd>>,
    rx: Option<Receiver<ReaderEvent>>,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    writer_thread: Option<JoinHandle<()>>,
    reader_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("capability", &self.cap)
            .field("pid", &self.pid)
            .field("dead", &self.dead)
            .field("next_req_id", &self.next_req_id)
            .finish()
    }
}

/// Working directory for a spawned engine.
enum Workdir {
    /// The executable's own directory (unstaged callers and transport tests).
    ExecutableParent,
    /// A package directory handle, entered with `fchdir` in the child.
    #[cfg(unix)]
    Fd(std::os::unix::io::RawFd),
}

struct WriteCmd {
    bytes: Vec<u8>,
    ack: SyncSender<io::Result<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameType {
    Ready,
    Chunk,
    Result,
    Error,
}

#[derive(Debug)]
struct Frame {
    id: String,
    kind: FrameType,
    data: Value,
}

enum ReaderEvent {
    Frame(Frame),
    Eof,
    ProtocolError(String),
    IoError(String),
}

enum ReadLineError {
    Oversized,
    TruncatedEof,
    Io(io::Error),
}

enum RecvPoll {
    Event(ReaderEvent),
    Cancelled,
    TimedOut,
    Disconnected,
}

impl Session {
    /// Spawns an external engine executable directly (no shell) with a scrubbed
    /// environment and completes the v1 `hello` -> `ready` handshake. The manager
    /// launches staged copies through `start_in_dir_fd`; this path serves tests.
    #[cfg_attr(all(unix, not(test)), allow(dead_code))]
    pub(crate) fn start(
        executable: &Path,
        cap: Capability,
        defaults: &Value,
    ) -> Result<Session> {
        Self::start_with_timeout(executable, cap, defaults, HANDSHAKE_TIMEOUT)
    }

    /// Spawns a staged private executable copy with its working directory set by
    /// `fchdir` to `workdir_fd`, a package directory handle opened without following
    /// symlinks. The handle must stay open until this returns.
    #[cfg(unix)]
    pub(crate) fn start_in_dir_fd(
        executable: &Path,
        workdir_fd: std::os::unix::io::RawFd,
        cap: Capability,
        defaults: &Value,
    ) -> Result<Session> {
        Self::spawn_and_handshake(
            executable,
            Workdir::Fd(workdir_fd),
            cap,
            defaults,
            HANDSHAKE_TIMEOUT,
        )
    }

    fn start_with_timeout(
        executable: &Path,
        cap: Capability,
        defaults: &Value,
        handshake_timeout: Duration,
    ) -> Result<Session> {
        Self::spawn_and_handshake(
            executable,
            Workdir::ExecutableParent,
            cap,
            defaults,
            handshake_timeout,
        )
    }

    fn spawn_and_handshake(
        executable: &Path,
        workdir: Workdir,
        cap: Capability,
        defaults: &Value,
        handshake_timeout: Duration,
    ) -> Result<Session> {
        ensure!(
            !executable.as_os_str().is_empty(),
            "engine executable path is empty"
        );
        let defaults_obj = match defaults {
            Value::Object(_) => defaults.clone(),
            Value::Null => Value::Object(Map::new()),
            _ => bail!("engine defaults must be a JSON object"),
        };

        validate_executable_file(executable)?;

        let mut cmd = Command::new(executable);
        cmd.env_clear();
        cmd.env("PATH", SCRUBBED_PATH);
        cmd.env("LC_ALL", "C.UTF-8");
        cmd.env("LANG", "C.UTF-8");
        cmd.env("TMPDIR", "/tmp");
        cmd.env("NO_COLOR", "1");
        cmd.env("HEIMDALL_ENGINE_PROTOCOL", PROTOCOL_VERSION.to_string());
        cmd.env("HEIMDALL_ENGINE_CAPABILITY", cap.key());

        match workdir {
            Workdir::ExecutableParent => {
                if let Some(parent) = executable.parent() {
                    if !parent.as_os_str().is_empty() {
                        cmd.current_dir(parent);
                    }
                }
            }
            #[cfg(unix)]
            Workdir::Fd(fd) => {
                // SAFETY: `fchdir` is async-signal-safe and touches no parent state. The
                // caller keeps `fd` open until spawn returns; it is O_CLOEXEC, so the
                // engine itself never inherits it.
                unsafe {
                    cmd.pre_exec(move || {
                        if libc::fchdir(fd) == 0 {
                            Ok(())
                        } else {
                            Err(io::Error::last_os_error())
                        }
                    });
                }
            }
        }

        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn engine executable {}", executable.display()))?;
        let pid = child.id();

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("failed to open private stdin pipe for engine"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("failed to open private stdout pipe for engine"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow!("failed to open private stderr pipe for engine"))?;

        let (write_tx, write_rx) = mpsc::sync_channel::<WriteCmd>(WRITER_QUEUE_CAP);
        let (read_tx, read_rx) = mpsc::sync_channel::<ReaderEvent>(READER_QUEUE_CAP);
        let stderr_tail = Arc::new(Mutex::new(Vec::<u8>::new()));

        // Build Session before spawning helper threads or handshaking so Drop
        // always cleans up the child process group on any early error.
        let mut session = Session {
            cap,
            child,
            pid,
            reaped: false,
            dead: false,
            next_req_id: 1,
            cancelled_ids: HashMap::new(),
            write_tx: Some(write_tx),
            rx: Some(read_rx),
            stderr_tail: Arc::clone(&stderr_tail),
            writer_thread: None,
            reader_thread: None,
            stderr_thread: None,
        };

        session.writer_thread = Some(
            thread::Builder::new()
                .name(format!("heimdall-eng-in-{pid}"))
                .spawn(move || writer_loop(stdin, write_rx))
                .context("failed to spawn engine stdin writer thread")?,
        );
        session.reader_thread = Some(
            thread::Builder::new()
                .name(format!("heimdall-eng-out-{pid}"))
                .spawn(move || reader_loop(stdout, read_tx))
                .context("failed to spawn engine stdout reader thread")?,
        );
        session.stderr_thread = Some(
            thread::Builder::new()
                .name(format!("heimdall-eng-err-{pid}"))
                .spawn(move || stderr_loop(stderr, stderr_tail))
                .context("failed to spawn engine stderr drainer thread")?,
        );

        let hello_id = "hello-1";
        let mut hello_data = Map::with_capacity(2);
        hello_data.insert("capability".to_string(), Value::from(cap.key()));
        hello_data.insert("defaults".to_string(), defaults_obj);
        let hello_bytes = encode_outbound_frame(hello_id, "hello", Value::Object(hello_data))?;

        let deadline = Instant::now().checked_add(handshake_timeout);
        session.write_frame_with_deadline(hello_bytes, deadline, &|| false)?;

        match session.recv_event_with_deadline(deadline, &|| false) {
            RecvPoll::Event(ReaderEvent::Frame(frame)) => {
                if frame.id != hello_id {
                    session.terminate_hard();
                    bail!(
                        "engine handshake id mismatch (expected '{hello_id}', got '{}')",
                        sanitize_short(&frame.id, MAX_ID_BYTES)
                    );
                }
                match frame.kind {
                    FrameType::Ready => {
                        let reported = frame.data.get("capability").and_then(Value::as_str);
                        if reported != Some(cap.key()) {
                            session.terminate_hard();
                            bail!(
                                "engine handshake capability mismatch (expected '{}')",
                                cap.key()
                            );
                        }
                        Ok(session)
                    }
                    FrameType::Error => {
                        session.terminate_hard();
                        bail!("engine refused handshake: {}", format_engine_error(&frame.data));
                    }
                    _ => {
                        session.terminate_hard();
                        bail!("engine sent unexpected frame type during handshake");
                    }
                }
            }
            RecvPoll::Event(ReaderEvent::Eof) | RecvPoll::Disconnected => {
                session.terminate_hard();
                bail!(
                    "engine exited before ready handshake{}",
                    session.stderr_suffix()
                );
            }
            RecvPoll::Event(ReaderEvent::ProtocolError(msg)) => {
                session.terminate_hard();
                bail!("engine handshake protocol error: {msg}");
            }
            RecvPoll::Event(ReaderEvent::IoError(msg)) => {
                session.terminate_hard();
                bail!("engine handshake read error: {msg}");
            }
            RecvPoll::TimedOut => {
                session.terminate_hard();
                bail!(
                    "engine handshake timed out{}",
                    session.stderr_suffix()
                );
            }
            RecvPoll::Cancelled => {
                session.terminate_hard();
                bail!("engine handshake cancelled");
            }
        }
    }

    /// Executes a single bounded request on the session, forwarding zero or more
    /// `chunk` data objects to `chunk` before returning the final `result` object.
    pub(crate) fn request(
        &mut self,
        data: Value,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
        chunk: &mut dyn FnMut(Value) -> Result<()>,
    ) -> Result<Value> {
        ensure!(!self.dead, "engine session is closed");
        ensure!(data.is_object(), "engine request data must be a JSON object");

        if cancelled() {
            bail!("engine request cancelled");
        }
        if timeout.is_zero() {
            bail!("engine request timed out");
        }

        self.check_child_alive()?;

        let mut stale_drained = 0usize;
        self.drain_queued_stale(&mut stale_drained)?;

        let seq = self.next_req_id;
        self.next_req_id = self
            .next_req_id
            .checked_add(1)
            .ok_or_else(|| anyhow!("engine request id counter overflow"))?;
        let req_id = format!("req-{seq}");
        let req_bytes = encode_outbound_frame(&req_id, "request", data)?;

        let deadline = Instant::now().checked_add(timeout);
        self.write_frame_with_deadline(req_bytes, deadline, cancelled)?;

        let mut chunks_seen = 0usize;
        loop {
            match self.recv_event_with_deadline(deadline, cancelled) {
                RecvPoll::Cancelled => {
                    self.cancel_in_flight(&req_id, seq);
                    bail!("engine request cancelled");
                }
                RecvPoll::TimedOut => {
                    self.terminate_hard();
                    bail!("engine request timed out{}", self.stderr_suffix());
                }
                RecvPoll::Disconnected => {
                    self.terminate_hard();
                    bail!("engine stdout closed{}", self.stderr_suffix());
                }
                RecvPoll::Event(ReaderEvent::Eof) => {
                    self.terminate_hard();
                    bail!("engine exited during request{}", self.stderr_suffix());
                }
                RecvPoll::Event(ReaderEvent::ProtocolError(msg)) => {
                    self.terminate_hard();
                    bail!("engine protocol error: {msg}");
                }
                RecvPoll::Event(ReaderEvent::IoError(msg)) => {
                    self.terminate_hard();
                    bail!("engine read error: {msg}");
                }
                RecvPoll::Event(ReaderEvent::Frame(frame)) => {
                    if frame.id != req_id {
                        self.handle_stale_frame(&frame, &mut stale_drained)?;
                        continue;
                    }
                    match frame.kind {
                        FrameType::Chunk => {
                            chunks_seen += 1;
                            if chunks_seen > MAX_CHUNKS_PER_REQUEST {
                                self.terminate_hard();
                                bail!(
                                    "engine exceeded maximum chunk count ({MAX_CHUNKS_PER_REQUEST})"
                                );
                            }
                            if let Err(cb_err) = chunk(frame.data) {
                                self.cancel_in_flight(&req_id, seq);
                                return Err(cb_err);
                            }
                        }
                        FrameType::Result => {
                            // Sequential NDJSON request completed: retire older cancelled IDs
                            // so late frames from earlier requests cannot pass silently later.
                            self.cancelled_ids.retain(|_, old_seq| *old_seq > seq);
                            return Ok(frame.data);
                        }
                        FrameType::Error => {
                            self.cancelled_ids.retain(|_, old_seq| *old_seq > seq);
                            bail!("{}", format_engine_error(&frame.data));
                        }
                        FrameType::Ready => {
                            self.terminate_hard();
                            bail!("engine sent unexpected ready frame during request");
                        }
                    }
                }
            }
        }
    }

    fn check_child_alive(&mut self) -> Result<()> {
        if self.reaped {
            self.dead = true;
            bail!("engine process has already exited");
        }
        match self.child.try_wait() {
            Ok(Some(status)) => {
                self.reaped = true;
                self.shutdown_internal(true);
                bail!(
                    "engine process exited unexpectedly ({status}){}",
                    self.stderr_suffix()
                );
            }
            Ok(None) => Ok(()),
            Err(e) => {
                self.shutdown_internal(true);
                bail!("failed to check engine process status: {e}");
            }
        }
    }

    fn write_frame_with_deadline(
        &mut self,
        bytes: Vec<u8>,
        deadline: Option<Instant>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        let (ack_tx, ack_rx) = mpsc::sync_channel::<io::Result<()>>(1);
        let send_res = match self.write_tx.as_ref() {
            Some(tx) => tx.try_send(WriteCmd { bytes, ack: ack_tx }),
            None => {
                self.terminate_hard();
                bail!("engine stdin writer is closed");
            }
        };
        if let Err(err) = send_res {
            self.terminate_hard();
            match err {
                TrySendError::Full(_) => bail!("engine stdin writer queue is full"),
                TrySendError::Disconnected(_) => bail!("engine stdin writer stopped"),
            }
        }

        loop {
            if cancelled() {
                self.terminate_hard();
                bail!("engine request cancelled while writing");
            }
            let step = match remaining_until(deadline) {
                Some(rem) if rem.is_zero() => {
                    self.terminate_hard();
                    bail!("engine request timed out while writing");
                }
                Some(rem) => rem.min(POLL_INTERVAL),
                None => POLL_INTERVAL,
            };
            match ack_rx.recv_timeout(step) {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(e)) => {
                    self.terminate_hard();
                    bail!("engine stdin write failed: {e}{}", self.stderr_suffix());
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.terminate_hard();
                    bail!("engine stdin writer stopped{}", self.stderr_suffix());
                }
                Err(RecvTimeoutError::Timeout) => continue,
            }
        }
    }

    fn recv_event_with_deadline(
        &self,
        deadline: Option<Instant>,
        cancelled: &dyn Fn() -> bool,
    ) -> RecvPoll {
        let Some(rx) = self.rx.as_ref() else {
            return RecvPoll::Disconnected;
        };
        loop {
            if cancelled() {
                return RecvPoll::Cancelled;
            }
            let step = match remaining_until(deadline) {
                Some(rem) if rem.is_zero() => return RecvPoll::TimedOut,
                Some(rem) => rem.min(POLL_INTERVAL),
                None => POLL_INTERVAL,
            };
            match rx.recv_timeout(step) {
                Ok(ev) => return RecvPoll::Event(ev),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return RecvPoll::Disconnected,
            }
        }
    }

    fn cancel_in_flight(&mut self, req_id: &str, seq: u64) {
        if self.cancelled_ids.len() >= MAX_TRACKED_CANCELLED_IDS {
            self.terminate_hard();
            return;
        }
        let Ok(cancel_bytes) =
            encode_outbound_frame(req_id, "cancel", Value::Object(Map::new()))
        else {
            self.terminate_hard();
            return;
        };
        let cancel_deadline = Instant::now().checked_add(CANCEL_WRITE_TIMEOUT);
        if self
            .write_frame_with_deadline(cancel_bytes, cancel_deadline, &|| false)
            .is_err()
        {
            // write_frame_with_deadline already called terminate_hard().
            return;
        }
        self.cancelled_ids.insert(req_id.to_string(), seq);
        let mut drained = 0usize;
        let _ = self.drain_queued_stale(&mut drained);
    }

    fn drain_queued_stale(&mut self, stale_drained: &mut usize) -> Result<()> {
        loop {
            let next = match self.rx.as_ref() {
                Some(rx) => rx.try_recv(),
                None => {
                    self.terminate_hard();
                    bail!("engine stdout channel is closed");
                }
            };
            match next {
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => {
                    self.terminate_hard();
                    bail!("engine stdout closed{}", self.stderr_suffix());
                }
                Ok(ReaderEvent::Eof) => {
                    self.terminate_hard();
                    bail!("engine exited unexpectedly{}", self.stderr_suffix());
                }
                Ok(ReaderEvent::ProtocolError(msg)) => {
                    self.terminate_hard();
                    bail!("engine protocol error: {msg}");
                }
                Ok(ReaderEvent::IoError(msg)) => {
                    self.terminate_hard();
                    bail!("engine read error: {msg}");
                }
                Ok(ReaderEvent::Frame(frame)) => {
                    self.handle_stale_frame(&frame, stale_drained)?;
                }
            }
        }
    }

    fn handle_stale_frame(&mut self, frame: &Frame, stale_drained: &mut usize) -> Result<()> {
        if !self.cancelled_ids.contains_key(&frame.id) {
            self.terminate_hard();
            bail!(
                "engine sent unexpected or stale frame id '{}'",
                sanitize_short(&frame.id, MAX_ID_BYTES)
            );
        }
        if frame.kind == FrameType::Ready {
            self.terminate_hard();
            bail!("engine sent unexpected ready frame");
        }
        *stale_drained += 1;
        if *stale_drained > MAX_STALE_FRAMES_PER_REQUEST {
            self.terminate_hard();
            bail!(
                "engine exceeded stale frame limit ({MAX_STALE_FRAMES_PER_REQUEST}) after cancel"
            );
        }
        if matches!(frame.kind, FrameType::Result | FrameType::Error) {
            self.cancelled_ids.remove(&frame.id);
        }
        Ok(())
    }

    fn terminate_hard(&mut self) {
        self.shutdown_internal(true);
    }

    fn shutdown_internal(&mut self, force_kill: bool) {
        self.dead = true;
        // Drop channels first:
        // - dropping write_tx lets writer thread exit and close child stdin (EOF).
        // - dropping rx unblocks reader thread if it is stalled on a full bounded queue.
        drop(self.write_tx.take());
        drop(self.rx.take());

        if !self.reaped {
            if force_kill {
                #[cfg(unix)]
                signal_process_group(self.pid, libc::SIGKILL);
                let _ = self.child.kill();
                let _ = self.child.wait();
                self.reaped = true;
            } else {
                let eof_deadline = Instant::now() + EOF_EXIT_GRACE;
                while !self.reaped && Instant::now() < eof_deadline {
                    match self.child.try_wait() {
                        Ok(Some(_)) => {
                            self.reaped = true;
                            break;
                        }
                        Ok(None) => thread::sleep(Duration::from_millis(5)),
                        Err(_) => break,
                    }
                }
                if !self.reaped {
                    #[cfg(unix)]
                    signal_process_group(self.pid, libc::SIGTERM);
                    let term_deadline = Instant::now() + SIGTERM_GRACE;
                    while !self.reaped && Instant::now() < term_deadline {
                        match self.child.try_wait() {
                            Ok(Some(_)) => {
                                self.reaped = true;
                                break;
                            }
                            Ok(None) => thread::sleep(Duration::from_millis(10)),
                            Err(_) => break,
                        }
                    }
                }
                if !self.reaped {
                    #[cfg(unix)]
                    signal_process_group(self.pid, libc::SIGKILL);
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    self.reaped = true;
                }
            }
        }

        if let Some(handle) = self.writer_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }

    fn stderr_suffix(&self) -> String {
        let guard = match self.stderr_tail.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.is_empty() {
            return String::new();
        }
        let text = String::from_utf8_lossy(&guard);
        let clean = sanitize_short(&text, MAX_ERROR_TEXT_CHARS);
        if clean.is_empty() {
            String::new()
        } else {
            format!(" (stderr: {clean})")
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown_internal(false);
    }
}

fn validate_executable_file(executable: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(executable).with_context(|| {
        format!(
            "engine executable does not exist: {}",
            executable.display()
        )
    })?;
    ensure!(
        meta.file_type().is_file(),
        "engine executable must be a regular file (not a symlink or directory): {}",
        executable.display()
    );
    #[cfg(unix)]
    ensure!(
        meta.permissions().mode() & 0o111 != 0,
        "engine executable is not marked executable: {}",
        executable.display()
    );
    Ok(())
}

fn remaining_until(deadline: Option<Instant>) -> Option<Duration> {
    deadline.map(|d| d.saturating_duration_since(Instant::now()))
}

#[cfg(unix)]
fn signal_process_group(pid: u32, sig: libc::c_int) {
    if let Ok(pgid) = libc::pid_t::try_from(pid) {
        if pgid > 0 {
            // SAFETY: `pgid > 0` targets only the child's dedicated process group
            // created with `process_group(0)` and is called only before the child
            // is reaped, preventing PID reuse races.
            unsafe {
                let _ = libc::kill(-pgid, sig);
            }
        }
    }
}

fn writer_loop(mut stdin: ChildStdin, rx: Receiver<WriteCmd>) {
    while let Ok(cmd) = rx.recv() {
        let res = stdin.write_all(&cmd.bytes).and_then(|()| stdin.flush());
        let failed = res.is_err();
        let _ = cmd.ack.send(res);
        if failed {
            break;
        }
    }
}

fn reader_loop(stdout: ChildStdout, tx: SyncSender<ReaderEvent>) {
    let mut reader = BufReader::new(stdout);
    loop {
        match read_bounded_line(&mut reader, MAX_FRAME_BYTES) {
            Ok(Some(raw_line)) => {
                let event = match parse_inbound_frame(&raw_line) {
                    Ok(frame) => ReaderEvent::Frame(frame),
                    Err(e) => ReaderEvent::ProtocolError(e.to_string()),
                };
                let is_error = matches!(event, ReaderEvent::ProtocolError(_));
                if tx.send(event).is_err() || is_error {
                    break;
                }
            }
            Ok(None) => {
                let _ = tx.send(ReaderEvent::Eof);
                break;
            }
            Err(ReadLineError::Oversized) => {
                let _ = tx.send(ReaderEvent::ProtocolError(format!(
                    "engine frame exceeded {MAX_FRAME_BYTES} byte limit"
                )));
                break;
            }
            Err(ReadLineError::TruncatedEof) => {
                let _ = tx.send(ReaderEvent::ProtocolError(
                    "engine closed stdout with a truncated NDJSON frame".to_string(),
                ));
                break;
            }
            Err(ReadLineError::Io(e)) => {
                let _ = tx.send(ReaderEvent::IoError(e.to_string()));
                break;
            }
        }
    }
}

fn stderr_loop(mut stderr: ChildStderr, tail: Arc<Mutex<Vec<u8>>>) {
    let mut buf = [0u8; 1024];
    loop {
        match stderr.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let mut guard = match tail.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if guard.len() < MAX_STDERR_BYTES {
                    let room = MAX_STDERR_BYTES - guard.len();
                    let take = n.min(room);
                    guard.extend_from_slice(&buf[..take]);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> std::result::Result<Option<Vec<u8>>, ReadLineError> {
    let mut line = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(ReadLineError::Io(e)),
        };
        if available.is_empty() {
            if line.is_empty() {
                return Ok(None);
            }
            return Err(ReadLineError::TruncatedEof);
        }
        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            let before_nl = &available[..nl_pos];
            if line.len().saturating_add(before_nl.len()) > max_bytes {
                reader.consume(nl_pos + 1);
                return Err(ReadLineError::Oversized);
            }
            line.extend_from_slice(before_nl);
            reader.consume(nl_pos + 1);
            return Ok(Some(line));
        }
        if line.len().saturating_add(available.len()) > max_bytes {
            let n = available.len();
            reader.consume(n);
            return Err(ReadLineError::Oversized);
        }
        line.extend_from_slice(available);
        let n = available.len();
        reader.consume(n);
    }
}

fn is_valid_frame_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'))
}

fn encode_outbound_frame(id: &str, frame_type: &str, data: Value) -> Result<Vec<u8>> {
    ensure!(is_valid_frame_id(id), "invalid outbound frame id");
    ensure!(
        data.is_object(),
        "outbound frame data must be a JSON object"
    );

    let mut frame = Map::with_capacity(4);
    frame.insert("v".to_string(), Value::from(PROTOCOL_VERSION));
    frame.insert("id".to_string(), Value::from(id));
    frame.insert("type".to_string(), Value::from(frame_type));
    frame.insert("data".to_string(), data);

    let mut bytes =
        serde_json::to_vec(&Value::Object(frame)).context("failed to encode engine frame")?;
    ensure!(
        bytes.len() <= MAX_FRAME_BYTES,
        "outbound engine frame exceeds {MAX_FRAME_BYTES} byte limit ({} bytes)",
        bytes.len()
    );
    bytes.push(b'\n');
    Ok(bytes)
}

fn parse_inbound_frame(raw_line: &[u8]) -> Result<Frame> {
    let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
    ensure!(!line.is_empty(), "empty NDJSON line");

    let text = std::str::from_utf8(line).context("engine frame is not valid UTF-8")?;
    let parsed: Value = serde_json::from_str(text).context("engine frame is not valid JSON")?;
    let Value::Object(mut obj) = parsed else {
        bail!("engine frame must be a JSON object");
    };

    let v = obj
        .remove("v")
        .ok_or_else(|| anyhow!("engine frame missing 'v'"))?;
    ensure!(
        v.as_u64() == Some(PROTOCOL_VERSION),
        "unsupported engine protocol version"
    );

    let id = match obj.remove("id") {
        Some(Value::String(s)) => s,
        _ => bail!("engine frame missing string 'id'"),
    };
    ensure!(is_valid_frame_id(&id), "invalid engine frame 'id'");

    let kind = match obj.remove("type") {
        Some(Value::String(t)) => match t.as_str() {
            "ready" => FrameType::Ready,
            "chunk" => FrameType::Chunk,
            "result" => FrameType::Result,
            "error" => FrameType::Error,
            _ => bail!("unexpected engine frame type"),
        },
        _ => bail!("engine frame missing string 'type'"),
    };

    let data = obj
        .remove("data")
        .ok_or_else(|| anyhow!("engine frame missing 'data'"))?;
    ensure!(data.is_object(), "engine frame 'data' must be a JSON object");
    ensure!(
        obj.is_empty(),
        "engine frame contains unexpected top-level fields"
    );

    Ok(Frame { id, kind, data })
}

fn format_engine_error(data: &Value) -> String {
    let code = data
        .get("code")
        .and_then(Value::as_str)
        .map(|s| sanitize_short(s, 64))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "engine_error".to_string());
    let msg = data
        .get("message")
        .and_then(Value::as_str)
        .map(|s| sanitize_short(s, MAX_ERROR_TEXT_CHARS))
        .filter(|s| !s.is_empty());
    match msg {
        Some(m) => format!("engine error ({code}): {m}"),
        None => format!("engine error ({code})"),
    }
}

fn sanitize_short(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for ch in raw.chars() {
        if count >= max_chars {
            break;
        }
        if ch.is_control() {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
                count += 1;
            }
        } else {
            out.push(ch);
            count += 1;
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn fixture_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lab/engines-v1/example.echo")
    }

    fn fixture_bin() -> PathBuf {
        fixture_dir().join("bin/engine")
    }

    /// A fresh private copy of the reference fixture in a temp package folder, so the
    /// tests launch it the way the manager launches a staged engine. Kept alive with its
    /// session.
    struct FixtureCopy {
        _dir: tempfile::TempDir,
        package: fs::File,
        exe: PathBuf,
    }

    fn fixture_copy() -> FixtureCopy {
        let dir = tempfile::TempDir::new().expect("fixture temp dir");
        let package_dir = dir.path().join("example.echo");
        fs::create_dir_all(package_dir.join("bin")).expect("fixture package dir");
        let exe = package_dir.join("bin/engine");
        fs::write(&exe, fs::read(fixture_bin()).expect("read reference fixture")).expect("write fixture copy");
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).expect("fixture mode");
        let package = fs::File::open(&package_dir).expect("open fixture package dir");
        FixtureCopy { _dir: dir, package, exe }
    }

    /// A session on a fixture copy, started exactly as the manager starts staged engines
    /// (`fchdir` into the package handle, no shell). Derefs to the `Session`.
    struct Fixture {
        session: Session,
        _copy: FixtureCopy,
    }

    impl std::ops::Deref for Fixture {
        type Target = Session;
        fn deref(&self) -> &Session {
            &self.session
        }
    }

    impl std::ops::DerefMut for Fixture {
        fn deref_mut(&mut self) -> &mut Session {
            &mut self.session
        }
    }

    fn start_fixture(defaults: &Value) -> Result<Fixture> {
        start_fixture_with_timeout(defaults, HANDSHAKE_TIMEOUT)
    }

    fn start_fixture_with_timeout(defaults: &Value, timeout: Duration) -> Result<Fixture> {
        use std::os::unix::io::AsRawFd;
        let copy = fixture_copy();
        let session = Session::spawn_and_handshake(
            &copy.exe,
            Workdir::Fd(copy.package.as_raw_fd()),
            Capability::Decider,
            defaults,
            timeout,
        )?;
        Ok(Fixture { session, _copy: copy })
    }

    fn never_cancelled() -> bool {
        false
    }

    #[cfg(unix)]
    fn pid_is_alive(pid: u32) -> bool {
        if let Ok(p) = libc::pid_t::try_from(pid) {
            if p > 0 {
                // SAFETY: signal 0 checks process existence without delivering a signal.
                let rc = unsafe { libc::kill(p, 0) };
                if rc == 0 {
                    return true;
                }
                return io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
            }
        }
        false
    }

    #[cfg(unix)]
    fn wait_until_dead(pid: u32, max_wait: Duration) -> bool {
        let deadline = Instant::now() + max_wait;
        while Instant::now() < deadline {
            if !pid_is_alive(pid) {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        !pid_is_alive(pid)
    }

    #[test]
    fn session_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<Session>();
    }

    #[test]
    fn fixture_manifest_is_valid_v1_package() {
        let manifest_path = fixture_dir().join("manifest.json");
        let raw = fs::read_to_string(&manifest_path).expect("read fixture manifest.json");
        let manifest: Value = serde_json::from_str(&raw).expect("parse fixture manifest.json");
        assert_eq!(manifest["schema"], json!(1));
        assert_eq!(manifest["id"], json!("example.echo"));
        assert_eq!(manifest["capability"], json!("decider"));
        assert_eq!(manifest["protocol"], json!(1));
        assert_eq!(manifest["executable"], json!("bin/engine"));
        assert!(manifest["assets"].is_array());
        assert!(manifest["defaults"].is_object());
        validate_executable_file(&fixture_bin()).expect("fixture bin/engine is valid executable");
    }

    #[test]
    fn handshake_echo_streaming_and_reuse() {
        let mut session = start_fixture(&json!({"prefix": "custom"}))
        .expect("start fixture session");

        let mut chunks = Vec::new();
        let res = session
            .request(
                json!({
                    "op": "echo",
                    "task": "route",
                    "input": {"text": "hello"},
                    "chunks": [{"step": 1}, {"step": 2}]
                }),
                Duration::from_secs(3),
                &never_cancelled,
                &mut |c| {
                    chunks.push(c);
                    Ok(())
                },
            )
            .expect("first request");

        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0], json!({"index": 0, "value": {"step": 1}}));
        assert_eq!(chunks[1], json!({"index": 1, "value": {"step": 2}}));
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["capability"], json!("decider"));
        assert_eq!(res["prefix"], json!("custom"));
        assert_eq!(res["task"], json!("route"));

        let res2 = session
            .request(
                json!({"op": "echo", "task": "second"}),
                Duration::from_secs(3),
                &never_cancelled,
                &mut |_| Ok(()),
            )
            .expect("second request");
        assert_eq!(res2["task"], json!("second"));
    }

    #[test]
    fn env_is_scrubbed_and_no_shell() {
        let mut session = start_fixture(&json!({}))
            .expect("start fixture");

        let res = session
            .request(
                json!({"op": "inspect_env"}),
                Duration::from_secs(3),
                &never_cancelled,
                &mut |_| Ok(()),
            )
            .expect("inspect_env");

        let child_env = res["env"].as_object().expect("env object");
        assert_eq!(child_env.get("PATH"), Some(&json!(SCRUBBED_PATH)));
        assert_eq!(child_env.get("NO_COLOR"), Some(&json!("1")));
        assert_eq!(child_env.get("HEIMDALL_ENGINE_PROTOCOL"), Some(&json!("1")));
        assert_eq!(
            child_env.get("HEIMDALL_ENGINE_CAPABILITY"),
            Some(&json!("decider"))
        );

        for forbidden in [
            "HOME",
            "USER",
            "LOGNAME",
            "SHELL",
            "SSH_AUTH_SOCK",
            "CARGO",
            "CARGO_MANIFEST_DIR",
            "CARGO_PKG_NAME",
        ] {
            assert!(
                !child_env.contains_key(forbidden),
                "child inherited host env var {forbidden}"
            );
        }

        // Verify no host secret-like env vars leaked into child.
        for (k, _) in std::env::vars() {
            let upper = k.to_ascii_uppercase();
            if upper.contains("KEY")
                || upper.contains("TOKEN")
                || upper.contains("SECRET")
                || upper.contains("PASSWORD")
                || upper.contains("AUTH")
            {
                assert!(
                    !child_env.contains_key(&k),
                    "child inherited sensitive host env var {k}"
                );
            }
        }

        // No shell invocation: shell metacharacters are treated as a literal path and fail.
        let shell_attempt = Session::start(
            Path::new("/bin/echo hello; echo should_not_run"),
            Capability::Decider,
            &json!({}),
        );
        assert!(shell_attempt.is_err());
    }

    /// The reference fixture must read NDJSON however the pipe delivers it: one frame
    /// split across writes, and several frames in one write. Its reader once dropped
    /// every byte it read and never answered the handshake.
    #[test]
    fn fixture_reads_fragmented_and_batched_frames() {
        use std::process::{Command, Stdio};

        let copy = fixture_copy();
        let mut child = Command::new(&copy.exe)
            .current_dir(copy.exe.parent().unwrap().parent().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn fixture copy");
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel::<String>();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(line) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        let mut next = |what: &str| -> Value {
            match rx.recv_timeout(HANDSHAKE_TIMEOUT) {
                Ok(line) => serde_json::from_str(&line).expect("fixture writes JSON lines"),
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("fixture sent no {what}");
                }
            }
        };

        // The hello arrives in three pieces, the newline last on its own.
        let hello = r#"{"v":1,"id":"hello-1","type":"hello","data":{"capability":"decider","defaults":{}}}"#;
        let (head, tail) = hello.split_at(17);
        for piece in [head, tail, "\n"] {
            stdin.write_all(piece.as_bytes()).unwrap();
            stdin.flush().unwrap();
            thread::sleep(Duration::from_millis(30));
        }
        let ready = next("ready");
        assert_eq!(ready["type"], "ready");
        assert_eq!(ready["id"], "hello-1");
        assert_eq!(ready["data"]["capability"], "decider");

        // Two whole requests and the first half of a third in one write; the rest later.
        let frame = |id: &str, input: &str| {
            format!(r#"{{"v":1,"id":"{id}","type":"request","data":{{"op":"echo","input":"{input}"}}}}"#)
        };
        let third = frame("r3", "three");
        let (third_head, third_tail) = third.split_at(third.len() / 2);
        let batch = format!("{}\n{}\n{}", frame("r1", "one"), frame("r2", "two"), third_head);
        stdin.write_all(batch.as_bytes()).unwrap();
        stdin.flush().unwrap();
        for (id, input) in [("r1", "one"), ("r2", "two")] {
            let result = next(id);
            assert_eq!(result["type"], "result", "{result}");
            assert_eq!(result["id"], id);
            assert_eq!(result["data"]["input"], input);
        }
        thread::sleep(Duration::from_millis(30));
        stdin.write_all(format!("{third_tail}\n").as_bytes()).unwrap();
        stdin.flush().unwrap();
        let result = next("r3");
        assert_eq!(result["id"], "r3");
        assert_eq!(result["data"]["input"], "three");

        // End of input ends the fixture cleanly.
        drop(stdin);
        let status = child.wait().expect("fixture exits at end of input");
        assert!(status.success(), "{status}");
        reader.join().unwrap();
    }

    #[test]
    fn handshake_rejects_invalid_ready_and_timeout() {
        for mode in [
            "wrong_capability",
            "bad_hello_id",
            "malformed_ready",
            "exit_early",
        ] {
            // Each mode must fail for its own reason: a fixture that never starts would
            // otherwise "pass" every case by timing out.
            let expected = match mode {
                "wrong_capability" => "capability mismatch",
                "bad_hello_id" => "id mismatch",
                "malformed_ready" => "protocol error",
                _ => "exited before ready",
            };
            let err = match start_fixture(&json!({"test_mode": mode})) {
                Ok(_) => panic!("expected handshake error for mode {mode}"),
                Err(err) => err.to_string(),
            };
            assert!(err.contains(expected), "mode {mode}: {err}");
        }

        let start = Instant::now();
        let res = start_fixture_with_timeout(&json!({"test_mode": "hang_ready"}), Duration::from_millis(150));
        assert!(res.is_err(), "expected handshake timeout");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "handshake timeout took too long: {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn engine_error_frame_preserves_session() {
        let mut session = start_fixture(&json!({}))
            .expect("start fixture");

        let err = session
            .request(
                json!({"op": "error", "code": "invalid_input", "message": "missing text"}),
                Duration::from_secs(3),
                &never_cancelled,
                &mut |_| Ok(()),
            )
            .expect_err("expected protocol error frame");
        let text = err.to_string();
        assert!(text.contains("invalid_input"), "unexpected error: {text}");
        assert!(text.contains("missing text"), "unexpected error: {text}");

        // Session must remain reusable after a well-formed error frame.
        let ok = session
            .request(
                json!({"op": "echo", "task": "after-error"}),
                Duration::from_secs(3),
                &never_cancelled,
                &mut |_| Ok(()),
            )
            .expect("session usable after error frame");
        assert_eq!(ok["task"], json!("after-error"));
    }

    #[test]
    fn cancel_clears_stale_ids_and_keeps_session_clean() {
        let mut session = start_fixture(&json!({}))
            .expect("start fixture");

        let flag = Arc::new(AtomicBool::new(false));
        let trigger = Arc::clone(&flag);
        let flipper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            trigger.store(true, Ordering::SeqCst);
        });

        let start = Instant::now();
        let mut req1_chunks = Vec::new();
        let err = session
            .request(
                json!({
                    "op": "delay_cancel",
                    "delay_ms": 5000,
                    "emit_late_chunk": true
                }),
                Duration::from_secs(5),
                &|| flag.load(Ordering::SeqCst),
                &mut |c| {
                    req1_chunks.push(c);
                    Ok(())
                },
            )
            .expect_err("expected cancellation");
        let _ = flipper.join();

        assert!(
            err.to_string().contains("cancelled"),
            "unexpected error: {err}"
        );
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(req1_chunks.is_empty());

        // Subsequent request must clear stale req-1 frames without exposing them to req-2.
        let mut req2_chunks = Vec::new();
        let res2 = session
            .request(
                json!({"op": "echo", "task": "after-cancel"}),
                Duration::from_secs(3),
                &never_cancelled,
                &mut |c| {
                    req2_chunks.push(c);
                    Ok(())
                },
            )
            .expect("req-2 should succeed cleanly after cancel");
        assert!(
            req2_chunks.is_empty(),
            "stale chunk from req-1 leaked into req-2: {req2_chunks:?}"
        );
        assert_eq!(res2["task"], json!("after-cancel"));
    }

    #[test]
    fn rejects_mismatched_and_late_stale_ids() {
        // 1. Mismatched unknown ID during active request.
        let mut s1 = start_fixture(&json!({}))
            .expect("start fixture");
        let err = s1
            .request(
                json!({"op": "stale_id", "fake_id": "req-999"}),
                Duration::from_secs(3),
                &never_cancelled,
                &mut |_| Ok(()),
            )
            .expect_err("mismatched id must fail");
        assert!(err.to_string().contains("stale") || err.to_string().contains("unexpected"));
        assert!(s1
            .request(
                json!({"op": "echo"}),
                Duration::from_secs(1),
                &never_cancelled,
                &mut |_| Ok(()),
            )
            .is_err());

        // 2. Late frame emitted for an already-completed request ID.
        let mut s2 = start_fixture(&json!({}))
            .expect("start fixture");
        let first = s2
            .request(
                json!({"op": "late_after_done"}),
                Duration::from_secs(3),
                &never_cancelled,
                &mut |_| Ok(()),
            )
            .expect("first result succeeds");
        assert_eq!(first["ok"], json!(true));
        thread::sleep(Duration::from_millis(30));
        let second = s2.request(
            json!({"op": "echo"}),
            Duration::from_secs(3),
            &never_cancelled,
            &mut |_| Ok(()),
        );
        assert!(
            second.is_err(),
            "late frame for already-completed id must be rejected"
        );

        // 3. Duplicate late frame emitted after a cancelled request already terminated.
        let mut s3 = start_fixture(&json!({}))
            .expect("start fixture");
        let flag = Arc::new(AtomicBool::new(false));
        let trigger = Arc::clone(&flag);
        let flipper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            trigger.store(true, Ordering::SeqCst);
        });
        let _ = s3
            .request(
                json!({
                    "op": "delay_cancel",
                    "delay_ms": 5000,
                    "emit_double_after_cancel": true
                }),
                Duration::from_secs(5),
                &|| flag.load(Ordering::SeqCst),
                &mut |_| Ok(()),
            )
            .expect_err("expected cancel");
        let _ = flipper.join();
        thread::sleep(Duration::from_millis(40));
        let after_double = s3.request(
            json!({"op": "echo"}),
            Duration::from_secs(3),
            &never_cancelled,
            &mut |_| Ok(()),
        );
        assert!(
            after_double.is_err(),
            "duplicate late frame after cancelled request terminated must be rejected"
        );
    }

    #[test]
    fn rejects_malformed_oversized_and_schema_violations() {
        for op in [
            "malformed",
            "oversized",
            "bad_version",
            "bad_data_type",
            "extra_top_field",
            "too_many_chunks",
        ] {
            let mut session = start_fixture(&json!({}))
                .expect("start fixture");
            let res = session.request(
                json!({"op": op}),
                Duration::from_secs(5),
                &never_cancelled,
                &mut |_| Ok(()),
            );
            assert!(res.is_err(), "expected failure for op {op}");
            assert!(
                session
                    .request(
                        json!({"op": "echo"}),
                        Duration::from_secs(1),
                        &never_cancelled,
                        &mut |_| Ok(()),
                    )
                    .is_err(),
                "session should be closed after protocol failure {op}"
            );
        }

        // Non-object request data is rejected locally without killing the session.
        let mut session = start_fixture(&json!({}))
            .expect("start fixture");
        assert!(session
            .request(
                json!(["not", "an", "object"]),
                Duration::from_secs(1),
                &never_cancelled,
                &mut |_| Ok(()),
            )
            .is_err());
        let ok = session
            .request(
                json!({"op": "echo", "task": "still-alive"}),
                Duration::from_secs(3),
                &never_cancelled,
                &mut |_| Ok(()),
            )
            .expect("session stays healthy on client-side bad data");
        assert_eq!(ok["task"], json!("still-alive"));
    }

    #[test]
    fn deadline_and_cancel_hold_even_with_blocked_writer() {
        // 512 KiB exceeds macOS 64 KiB pipe buffer so write_all blocks when child stops reading.
        let big_blob = "x".repeat(512 * 1024);

        // 1. Deadline while writer is blocked.
        let mut s1 = start_fixture(&json!({"test_mode": "block_stdin"}))
        .expect("start block_stdin fixture");
        let pid1 = s1.pid;
        let start = Instant::now();
        let err = s1
            .request(
                json!({"op": "echo", "blob": big_blob}),
                Duration::from_millis(120),
                &never_cancelled,
                &mut |_| Ok(()),
            )
            .expect_err("blocked writer must hit deadline");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "blocked writer deadline took too long: {:?}",
            start.elapsed()
        );
        assert!(
            err.to_string().contains("timed out"),
            "unexpected blocked writer error: {err}"
        );
        #[cfg(unix)]
        assert!(
            wait_until_dead(pid1, Duration::from_millis(500)),
            "child {pid1} still alive after blocked-writer timeout"
        );

        // 2. Cancellation while writer is blocked.
        let mut s2 = start_fixture(&json!({"test_mode": "block_stdin"}))
        .expect("start block_stdin fixture for cancel");
        let pid2 = s2.pid;
        let flag = Arc::new(AtomicBool::new(false));
        let trigger = Arc::clone(&flag);
        let flipper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            trigger.store(true, Ordering::SeqCst);
        });
        let start2 = Instant::now();
        let err2 = s2
            .request(
                json!({"op": "echo", "blob": big_blob}),
                Duration::from_secs(5),
                &|| flag.load(Ordering::SeqCst),
                &mut |_| Ok(()),
            )
            .expect_err("blocked writer must honor cancel");
        let _ = flipper.join();
        assert!(
            start2.elapsed() < Duration::from_secs(2),
            "blocked writer cancel took too long: {:?}",
            start2.elapsed()
        );
        assert!(
            err2.to_string().contains("cancelled"),
            "unexpected blocked writer cancel error: {err2}"
        );
        #[cfg(unix)]
        assert!(
            wait_until_dead(pid2, Duration::from_millis(500)),
            "child {pid2} still alive after blocked-writer cancel"
        );
    }

    #[test]
    fn chunk_callback_error_cancels_and_propagates() {
        let mut session = start_fixture(&json!({}))
            .expect("start fixture");

        let mut seen = 0usize;
        let err = session
            .request(
                json!({"op": "echo", "chunks": [1, 2, 3]}),
                Duration::from_secs(3),
                &never_cancelled,
                &mut |_| {
                    seen += 1;
                    bail!("stop stream");
                },
            )
            .expect_err("chunk error must abort request");
        assert_eq!(seen, 1);
        assert!(err.to_string().contains("stop stream"));

        // Follow-up request must not receive leftover chunks 2 or 3.
        let mut next_chunks = Vec::new();
        let res = session
            .request(
                json!({"op": "echo", "task": "clean"}),
                Duration::from_secs(3),
                &never_cancelled,
                &mut |c| {
                    next_chunks.push(c);
                    Ok(())
                },
            )
            .expect("next request after chunk error");
        assert!(next_chunks.is_empty());
        assert_eq!(res["task"], json!("clean"));
    }

    #[test]
    fn child_and_grandchild_cleanup_on_drop_and_timeout() {
        // 1. Clean drop terminates child.
        let session = start_fixture(&json!({}))
            .expect("start fixture");
        let drop_pid = session.pid;
        drop(session);
        #[cfg(unix)]
        assert!(
            wait_until_dead(drop_pid, Duration::from_millis(500)),
            "child {drop_pid} survived session drop"
        );

        // 2. Timeout kills entire process group including grandchild holding pipes.
        let mut session = start_fixture(&json!({}))
            .expect("start fixture");
        let mut child_pid = None;
        let mut grandchild_pid = None;
        let start = Instant::now();
        let err = session
            .request(
                json!({"op": "spawn_grandchild_hang"}),
                Duration::from_millis(200),
                &never_cancelled,
                &mut |c| {
                    child_pid = c["pid"].as_u64().map(|v| v as u32);
                    grandchild_pid = c["grandchild_pid"].as_u64().map(|v| v as u32);
                    Ok(())
                },
            )
            .expect_err("hanging engine must time out");
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(err.to_string().contains("timed out"));

        let cpid = child_pid.expect("received child pid chunk");
        let gpid = grandchild_pid.expect("received grandchild pid chunk");
        #[cfg(unix)]
        {
            assert!(
                wait_until_dead(cpid, Duration::from_millis(500)),
                "child {cpid} survived timeout cleanup"
            );
            assert!(
                wait_until_dead(gpid, Duration::from_millis(500)),
                "grandchild {gpid} survived process-group kill"
            );
        }
    }

    #[test]
    fn stderr_spam_does_not_deadlock() {
        let mut session = start_fixture(&json!({}))
            .expect("start fixture");
        let res = session
            .request(
                json!({"op": "spam_stderr"}),
                Duration::from_secs(3),
                &never_cancelled,
                &mut |_| Ok(()),
            )
            .expect("stderr spam must not deadlock");
        assert_eq!(res["ok"], json!(true));
    }
}
