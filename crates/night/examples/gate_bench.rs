//! CPU per gate poll, before (a direct power and idle read on every call) and after (power on notification, idle
//! cached 250 ms). Toby, 8 Dec 15:47. `cargo run --release -p heimdall-night --example gate_bench`
use std::time::{Duration, Instant};
fn cpu() -> Duration {
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
    let t = |v: libc::timeval| Duration::from_secs(v.tv_sec as u64) + Duration::from_micros(v.tv_usec as u64);
    t(u.ru_utime) + t(u.ru_stime)
}
fn run(name: &str, f: &dyn Fn() -> bool, wall: Duration) {
    let (c0, t0) = (cpu(), Instant::now());
    let mut n = 0u64;
    while t0.elapsed() < wall {
        assert!(f() || true);
        n += 1;
    }
    let (c, w) = (cpu() - c0, t0.elapsed());
    println!("{name}: {n} polls in {:.2} s, {:.2} µs CPU per poll, {:.0} polls/s", w.as_secs_f64(), c.as_secs_f64() * 1e6 / n as f64, n as f64 / w.as_secs_f64());
}
fn main() {
    let wall = Duration::from_secs(3);
    run("before (direct read)", &|| heimdall_night::gate::state_uncached().is_ok_and(|s| s.eligible()), wall);
    let r0 = heimdall_night::gate::POWER_READS.load(std::sync::atomic::Ordering::Relaxed);
    run("after (notification + idle cache)", &|| heimdall_night::gate::state().is_ok_and(|s| s.eligible()), wall);
    println!("power-source reads during the after run: {}", heimdall_night::gate::POWER_READS.load(std::sync::atomic::Ordering::Relaxed) - r0);
}
