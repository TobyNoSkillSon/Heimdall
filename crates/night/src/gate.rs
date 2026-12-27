//! Fail-closed gate. No Accessibility or capture permission is requested.
use anyhow::{bail, ensure, Result};
use std::{
    process::{Command, Stdio},
    time::{Duration, Instant},
};
#[derive(Clone, Copy, Debug)]
pub struct State {
    pub on_ac: bool,
    pub idle_seconds: f64,
}
pub const IDLE_SECONDS: f64 = 300.;
impl State {
    pub fn eligible(self) -> bool {
        self.on_ac && self.idle_seconds.is_finite() && self.idle_seconds >= IDLE_SECONDS
    }
}
pub fn bounded_output(command: &mut Command) -> Result<String> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let start = Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if start.elapsed() > Duration::from_secs(2) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("system probe timed out");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success() && output.stdout.len() < 65536,
        "system probe failed"
    );
    Ok(String::from_utf8(output.stdout)?)
}
/// The gate as callers poll it, often once per decoded block (the old embedder's backlog `more`). Toby, 8 Dec 15:47,
/// on a sample with `IOPSCopyPowerSourcesInfo` at 45% of the embedding thread: "It's absolutely ridiculous." So the
/// power source is read only when the system posts a power-source change (`notify_check`, a shared-memory read, no
/// IPC), and idle time at most every `IDLE_CACHE`. Fail-closed as before: an unreadable or unknown source is never
/// cached and denies.
#[cfg(target_os = "macos")]
pub fn state() -> Result<State> {
    use std::sync::Mutex;
    struct Cache {
        on_ac: Option<bool>,
        idle: Option<(Instant, f64)>,
    }
    static CACHE: Mutex<Cache> = Mutex::new(Cache { on_ac: None, idle: None });
    let changed = power_changed();
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let on_ac = match c.on_ac {
        Some(v) if !changed => v,
        _ => {
            c.on_ac = None;
            let v = power_on_ac()?;
            // Without a notification token every call reads again (the old behaviour), never a stale value.
            if notify_token().is_some() {
                c.on_ac = Some(v);
            }
            v
        }
    };
    let idle_seconds = match c.idle {
        Some((at, v)) if at.elapsed() < IDLE_CACHE => v,
        _ => {
            let v = idle_seconds();
            c.idle = Some((Instant::now(), v));
            v
        }
    };
    Ok(State { on_ac, idle_seconds })
}
/// How long an idle-time reading is reused (the gate opens work at 300 s idle; 250 ms of staleness is harmless).
pub const IDLE_CACHE: Duration = Duration::from_millis(250);
/// The gate read straight from the system on every call (the behaviour before 8 Dec), for measurement and tests.
#[cfg(target_os = "macos")]
pub fn state_uncached() -> Result<State> {
    Ok(State { on_ac: power_on_ac()?, idle_seconds: idle_seconds() })
}
#[cfg(target_os = "macos")]
fn idle_seconds() -> f64 {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, event: u32) -> f64;
    }
    unsafe { CGEventSourceSecondsSinceLastEventType(0, u32::MAX) }
}
/// The notify(3) token for `kIOPSNotifyPowerSource` ("com.apple.system.powersources.source"), registered once.
#[cfg(target_os = "macos")]
fn notify_token() -> Option<i32> {
    static TOKEN: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    *TOKEN.get_or_init(|| {
        unsafe extern "C" {
            fn notify_register_check(name: *const std::ffi::c_char, out_token: *mut i32) -> u32;
        }
        let mut token = 0i32;
        let status = unsafe { notify_register_check(c"com.apple.system.powersources.source".as_ptr(), &mut token) };
        (status == 0).then_some(token)
    })
}
/// Whether the power source changed since the last call (true on the first check, and when no token exists).
#[cfg(target_os = "macos")]
fn power_changed() -> bool {
    unsafe extern "C" {
        fn notify_check(token: i32, check: *mut i32) -> u32;
    }
    let Some(token) = notify_token() else { return true };
    let mut check = 0i32;
    let status = unsafe { notify_check(token, &mut check) };
    status != 0 || check != 0
}
/// Power-source reads since launch (tests and the gate benchmark count them).
pub static POWER_READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "macos")]
fn power_on_ac() -> Result<bool> {
    POWER_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    use std::{
        ffi::{c_void, CStr},
        ptr,
    };
    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPSCopyPowerSourcesInfo() -> *const c_void;
        fn IOPSGetProvidingPowerSourceType(info: *const c_void) -> *const c_void;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(value: *const c_void);
        fn CFStringGetCString(
            value: *const c_void,
            buffer: *mut i8,
            size: isize,
            encoding: u32,
        ) -> bool;
    }
    let info = unsafe { IOPSCopyPowerSourcesInfo() };
    ensure!(!info.is_null(), "power snapshot unavailable");
    let kind = unsafe { IOPSGetProvidingPowerSourceType(info) };
    let mut buffer = [0i8; 64];
    let valid = kind != ptr::null()
        && unsafe { CFStringGetCString(kind, buffer.as_mut_ptr(), 64, 0x08000100) };
    unsafe {
        CFRelease(info);
    }
    ensure!(valid, "power source unavailable");
    let kind = unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_str()?;
    ensure!(
        ["AC Power", "Battery Power", "UPS Power"].contains(&kind),
        "unknown power source"
    );
    Ok(kind == "AC Power")
}
#[cfg(not(target_os = "macos"))]
pub fn state() -> Result<State> {
    bail!("night gate requires macOS; no assumed idle/power state")
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A polling caller reads the power source once, then only on a posted change; the answer matches a direct read.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_gate_reads_power_on_change_not_on_every_call() {
        let direct = state_uncached().expect("this Mac reports its power source");
        let first = state().unwrap();
        assert_eq!(first.on_ac, direct.on_ac);
        let before = POWER_READS.load(std::sync::atomic::Ordering::Relaxed);
        for _ in 0..10_000 {
            assert_eq!(state().unwrap().on_ac, direct.on_ac);
        }
        let reads = POWER_READS.load(std::sync::atomic::Ordering::Relaxed) - before;
        assert!(reads <= 1, "{reads} power reads for 10,000 polls (one allowed for a real power change)");
    }
    #[test]
    fn power_and_idle_fail_closed() {
        for s in [
            State {
                on_ac: false,
                idle_seconds: 900.,
            },
            State {
                on_ac: true,
                idle_seconds: 299.9,
            },
            State {
                on_ac: true,
                idle_seconds: f64::NAN,
            },
        ] {
            assert!(!s.eligible());
        }
        assert!(State {
            on_ac: true,
            idle_seconds: 300.
        }
        .eligible());
    }
}

/// Only background scheduler/worker threads call this; live QoS is untouched.
#[cfg(target_os = "macos")]
pub fn background_thread() -> Result<()> {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, priority: i32) -> i32;
    }
    ensure!(
        unsafe { pthread_set_qos_class_self_np(0x09, 0) } == 0,
        "background QoS unavailable"
    );
    Ok(())
}
#[cfg(not(target_os = "macos"))]
pub fn background_thread() -> Result<()> {
    Ok(())
}
/// The calling thread at utility QoS (performance cores, normal I/O) until the guard drops, then background again.
/// For a job Toby asked to run fast in the day (the v2 backfill, 8 Dec 16:39: "the GPU is at 50%"); the scoped
/// threads it starts inherit it.
pub struct Utility(());
impl Utility {
    pub fn raise() -> Utility {
        #[cfg(target_os = "macos")]
        unsafe {
            unsafe extern "C" {
                fn pthread_set_qos_class_self_np(class: u32, priority: i32) -> i32;
            }
            pthread_set_qos_class_self_np(0x11, 0);
        }
        Utility(())
    }
}
impl Drop for Utility {
    fn drop(&mut self) { let _ = background_thread(); }
}
pub fn background() -> Result<()> {
    background_thread()?;
    // An unprivileged process cannot raise its priority back to 10 once it runs
    // nicer (a parent started under `nice -n 19`); that is already background.
    let applied = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 10) } == 0;
    ensure!(
        applied || unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) } >= 10,
        "background nice unavailable"
    );
    Ok(())
}
/// Bug note 2026-11-08T11-30-09: the speech-split helper ran at 127% CPU during a Discord call and the call's audio
/// glitched. Only its main thread was background; ONNX Runtime's worker thread is the library's own. This puts the
/// whole process in Darwin background (what `taskpolicy -b` sets): every thread, also ones a library starts later,
/// runs on efficiency cores with throttled I/O, below coreaudiod and the call app. Only a dedicated helper process
/// calls it; never Heimdall itself.
#[cfg(target_os = "macos")]
pub fn background_process() -> Result<()> {
    background()?;
    ensure!(
        unsafe { libc::setpriority(libc::PRIO_DARWIN_PROCESS, 0, libc::PRIO_DARWIN_BG) } == 0,
        "Darwin background unavailable"
    );
    Ok(())
}
#[cfg(not(target_os = "macos"))]
pub fn background_process() -> Result<()> {
    background()
}
/// What `background_process` set, read back: (process in Darwin background, this thread's QoS class).
#[cfg(target_os = "macos")]
pub fn background_state() -> (bool, u32) {
    unsafe extern "C" {
        fn qos_class_self() -> u32;
    }
    // Reads back 1, not PRIO_DARWIN_BG, once set (measured 9 Nov).
    let darwin_bg = unsafe { libc::getpriority(libc::PRIO_DARWIN_PROCESS, 0) } > 0;
    (darwin_bg, unsafe { qos_class_self() })
}

#[cfg(all(test, target_os = "macos"))]
mod background_process_tests {
    const CHILD: &str = "HEIMDALL_BACKGROUND_PROCESS_CHILD";
    const QOS_CLASS_BACKGROUND: u32 = 0x09;
    /// Runs in a re-executed copy of the test binary, so the test runner itself is never demoted.
    #[test]
    fn background_process_child() {
        if std::env::var_os(CHILD).is_none() {
            return;
        }
        assert_eq!(super::background_state().0, false, "a fresh process starts outside Darwin background");
        super::background_process().unwrap();
        assert_eq!(super::background_state(), (true, QOS_CLASS_BACKGROUND));
        assert!(unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) } >= 10);
        // A thread started afterwards (as ONNX Runtime's pool is) does not inherit the QoS class (measured 9 Nov: it
        // starts at default, 0x15), which is how the helper's second thread ran at full priority. The process-wide
        // Darwin background covers it: a spinning later thread measured scheduler priority 4, against 31 without.
        let later = std::thread::spawn(super::background_state).join().unwrap();
        assert!(later.0, "later thread outside Darwin background: {later:?}");
        println!("background-process-child-ok");
    }
    #[test]
    fn helper_process_runs_at_background_qos_with_its_later_threads() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "gate::background_process_tests::background_process_child", "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && text.contains("background-process-child-ok"), "{text}");
    }
}
