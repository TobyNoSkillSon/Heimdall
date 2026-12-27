//! A drop whose contents land after Toby's words finished still rides those words' turn (drop_reserve.rs, review
//! 14 Dec): files Photos or Mail only promised, through the real `Pipeline` with stubbed models and the fake Pi
//! (`plumbing_tests::rig`, the agent started and settled first as `ensure_agent` does in the app). The table of
//! promises is the app's one (main.rs fills it on the main thread); each test stamps its drop with a real wall-clock
//! moment no other test uses. His speech is placed on the real capture clock (`live_clock`), so the drop is bound by
//! when it happened, not by when it was handed on. The reservation's worker nudges the live loop through `internal`,
//! applied here as the live loop applies it. d1 says "not for Heimdall" to every final here: only the drop makes his
//! words a turn.
use super::drop_tests::png;
use super::plumbing_tests::{rig, timed, turn, Detect};
use super::*;

const S: u64 = 1_000_000_000;

/// Every wire Heimdall queued for or delivered to Pi.
fn wires(a: &Pipeline) -> Vec<String> {
    let Ok(db) = rusqlite::Connection::open(a.data.join("pi-spool.sqlite")) else { return vec![] };
    let Ok(mut q) = db.prepare("SELECT wire FROM deliveries") else { return vec![] };
    let rows: Vec<String> = q.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    rows.into_iter()
        .map(|wire| {
            let value: serde_json::Value = serde_json::from_str(&wire).unwrap();
            match value["archive_ref"].as_str() {
                Some(r) => String::from_utf8(heimdall_archive::store::read_log(&a.session, r).unwrap()).unwrap(),
                None => wire,
            }
        })
        .collect()
}

/// A wire as what was sent: its identity and payload, without the delivery state the spool rewrites in place as it
/// queues and delivers it (`priority` becomes "now" on a steering harness, `transcript_attempted`, retry marks;
/// crates/agent/src/lib.rs `deliver_permitted`), so two reads of one row taken at different moments compare equal and
/// any other wire, or a changed message, does not.
fn sent(wire: &str) -> serde_json::Value {
    let v: serde_json::Value = serde_json::from_str(wire).unwrap();
    let keep = ["uuid", "type", "from_toby", "message", "observation_ids", "observation_ceiling", "timestamp_ms", "delivery_epoch", "parent_tool_use_id"];
    serde_json::Value::Object(keep.iter().filter_map(|k| v.get(*k).map(|x| ((*k).to_owned(), x.clone()))).collect())
}

/// The rig with the fake Pi started and settled before anything is dropped (as the app has it running), and his
/// speech placed on the capture clock. Returns the wires already there (its start), so a check can see nothing more
/// went.
fn live_rig() -> (tempfile::TempDir, Pipeline, String, Vec<String>) {
    let (t, mut a, mic) = rig(true);
    a.drops.live_clock = true;
    a.ensure_agent().unwrap();
    a.agent.as_ref().unwrap().barrier().unwrap();
    settle(&mut a);
    let start = wires(&a);
    (t, a, mic, start)
}

/// Waits for a wire with every one of `all`, applying the reservation workers' completions as the live loop does
/// (they nudge it through `internal`; it never waits for them).
fn wire_with(a: &mut Pipeline, what: &str, all: &[&str]) -> String {
    let began = std::time::Instant::now();
    loop {
        settle(a);
        if let Some(w) = wires(a).into_iter().find(|w| all.iter().all(|t| w.contains(t))) {
            return w;
        }
        assert!(began.elapsed() < std::time::Duration::from_secs(20), "{what} never reached the agent: {:#?}", wires(a));
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The completions waiting on `internal`, applied.
fn settle(a: &mut Pipeline) {
    while let Ok(e) = a.internal.1.try_recv() {
        a.internal(e).unwrap();
    }
}

/// Runs the live loop until the held drop is let go: its internal events applied as they come, and its drop timer
/// fired whenever `drop_deadline` is due, as the live loop's timer does. Its worker writes the message (nothing landed:
/// empty) and nudges the loop; the written, empty drop then leaves at its next due look (the grace's end, `GRACE` +
/// `DETECT_LAG`). Fails if that never happens within `limit`: an unwritten reservation is looked at again every
/// `RECHECK` until its own limit (`PROMISE_LIMIT`, well past `limit`), so only the worker's message lets it go in time.
fn until_let_go(a: &mut Pipeline, limit: std::time::Duration) {
    let began = std::time::Instant::now();
    while let Some(due) = a.drop_deadline() {
        let left = limit.checked_sub(began.elapsed()).unwrap_or_else(|| panic!("the reservation's worker never let the place go"));
        let now = std::time::Instant::now();
        if due <= now {
            a.drop_tick().unwrap();
            continue;
        }
        let wait = left.min(due - now).min(std::time::Duration::from_millis(50));
        if let Ok(e) = a.internal.1.recv_timeout(wait) {
            a.internal(e).unwrap();
        }
    }
    settle(a);
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

/// The island's stamp for a drop `ago` before now on the wall clock: a real moment, never ahead of the clock, and one
/// no other test in this process took (the promise table is the app's one); a taken one moves a millisecond earlier.
fn stamp(ago: std::time::Duration) -> u64 {
    static TAKEN: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
    let mut taken = TAKEN.lock().unwrap();
    let mut at_ms = wall_ms() - ago.as_millis() as u64;
    while taken.contains(&at_ms) {
        at_ms -= 1;
    }
    taken.push(at_ms);
    at_ms
}

/// The island's promise: main.rs's callback, then the live loop.
fn promise(a: &mut Pipeline, at_ms: u64) {
    crate::drop_reserve::promises().promise(at_ms, std::time::Instant::now());
    a.action(ui::UiAction::DropPromised { at_ms }).unwrap();
}

/// A photo dragged out of Photos while he asks about it: the files land only after his final is in, yet they ride
/// his words' turn as one wake, never alone and never later. On the real clocks: his speech began 2 s ago and ended
/// 0.55 s ago (capture clock), the drop was 1 s ago (wall clock), inside his words; its promise reached the live loop
/// while he was speaking, and its files only after his final.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "drives the built-in agent (the fake Pi); Heimdall T3 has none: its relay-only path is the heimdall_t3_* tests")]
fn promised_files_landing_after_his_final_ride_his_turn() {
    let (t, mut a, mic, start) = live_rig();
    let shot = png(t.path());
    let began = capture::host_now_ns() - 2 * S;
    let text = "what is in this photo";
    let words = timed(text, began);
    assert!(words.last().unwrap().end_ns < capture::host_now_ns(), "his words are over on the capture clock, none ahead of it");
    let at_ms = stamp(std::time::Duration::from_millis(1000));
    turn(&mut a, &mic, began, text, Detect::Final, 0, Some(0.), 0, |a| {
        promise(a, at_ms);
        assert!(a.drop_deadline().is_some(), "its place is held from the drop");
    });
    // His final is in and the files have not landed: it is parked for them, and nothing has gone, with his words or
    // alone.
    settle(&mut a);
    a.agent.as_ref().unwrap().barrier().unwrap();
    assert!(a.drops.has_parked(), "his final waits for the promised files");
    assert_eq!(wires(&a), start, "nothing went before the files landed");
    let files = ui::drop::Dropped { items: vec![ui::drop::DropItem { kind: ui::drop::DropKind::Image, path: Some(shot.clone()), url: None, text: None }], at_ms };
    // They land, on the main thread (main.rs's callback), never through the live loop.
    assert_eq!(crate::drop_reserve::promises().fulfil(&files), crate::drop_reserve::Fulfil::Taken);
    let w = wire_with(&mut a, "his words with the photo", &[text, "dropped onto the notch as he said it", "\"type\":\"image\""]);
    assert!(w.contains(&shot.display().to_string()), "the photo rides by its path too: {w}");
    // Every limit passes: nothing more goes.
    a.drop_tick_at(std::time::Instant::now() + std::time::Duration::from_secs(60)).unwrap();
    settle(&mut a);
    a.agent.as_ref().unwrap().barrier().unwrap();
    let after = wires(&a);
    let before: Vec<_> = start.iter().map(|w| sent(w)).collect();
    let new: Vec<&String> = after.iter().filter(|w| !before.contains(&sent(w))).collect();
    assert_eq!(new.len(), 1, "one wake, his words with the photo, and nothing else: {new:#?}");
    assert_eq!(sent(new[0]), sent(&w), "the wake is the wire his words and the photo went in");
    assert_eq!(after.iter().filter(|w| w.contains(text)).count(), 1, "his words once: {after:#?}");
    assert_eq!(after.iter().filter(|w| w.contains(&shot.display().to_string())).count(), 1, "the photo once: {after:#?}");
    assert!(!after.iter().any(|w| w.contains("Toby dropped onto the notch:")), "never a turn of its own: {after:#?}");
    assert!(!a.drops.has_parked() && a.drop_deadline().is_none(), "nothing left waiting");
    // A second landing of the same files goes nowhere, and holds nothing.
    a.action(ui::UiAction::PromisedFiles(files)).unwrap();
    assert!(a.drop_deadline().is_none(), "nothing left waiting");
    a.drop_tick_at(std::time::Instant::now() + std::time::Duration::from_secs(60)).unwrap();
    settle(&mut a);
    a.agent.as_ref().unwrap().barrier().unwrap();
    let again: Vec<_> = wires(&a).iter().map(|w| sent(w)).collect();
    assert_eq!(again, after.iter().map(|w| sent(w)).collect::<Vec<_>>(), "the second landing sent nothing");
    a.tools.shutdown();
}

/// The island's word that nothing landed lets the place go at once, said on the island: nothing reaches the agent,
/// alone or later, and no wake.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "drives the built-in agent (the fake Pi); Heimdall T3 has none: its relay-only path is the heimdall_t3_* tests")]
fn a_promise_that_never_lands_sends_nothing() {
    let (_t, mut a, _mic, start) = live_rig();
    let at_ms = stamp(std::time::Duration::from_millis(2));
    promise(&mut a, at_ms);
    assert!(a.drop_deadline().is_some(), "its place is held from the drop");
    a.action(ui::UiAction::PromisedFiles(ui::drop::Dropped { items: vec![], at_ms })).unwrap();
    until_let_go(&mut a, std::time::Duration::from_secs(5));
    a.drop_tick_at(std::time::Instant::now() + std::time::Duration::from_secs(60)).unwrap();
    settle(&mut a);
    a.agent.as_ref().unwrap().barrier().unwrap();
    assert_eq!(wires(&a), start, "no wake and nothing sent");
    assert!(a.drop_deadline().is_none(), "nothing left waiting");
    a.tools.shutdown();
}

/// Files of a promise no longer known (forgotten, or never made here) reaching the live loop are never a drop.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "drives the built-in agent (the fake Pi); Heimdall T3 has none: its relay-only path is the heimdall_t3_* tests")]
fn very_late_promised_files_never_become_a_drop() {
    let (t, mut a, _mic, start) = live_rig();
    let shot = png(t.path());
    let files = ui::drop::Dropped { items: vec![ui::drop::DropItem { kind: ui::drop::DropKind::Image, path: Some(shot), url: None, text: None }], at_ms: stamp(std::time::Duration::from_millis(3)) };
    a.action(ui::UiAction::PromisedFiles(files)).unwrap();
    assert!(a.drop_deadline().is_none(), "no place held, no drop made");
    a.drop_tick_at(std::time::Instant::now() + std::time::Duration::from_secs(60)).unwrap();
    settle(&mut a);
    a.agent.as_ref().unwrap().barrier().unwrap();
    assert_eq!(wires(&a), start, "no wake and nothing sent");
    a.tools.shutdown();
}
