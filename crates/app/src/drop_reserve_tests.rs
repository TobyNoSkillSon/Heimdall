//! A drop's place held while its contents are made ready (drop_reserve.rs): the promise table the main thread and the
//! live loop share, and the screening worker's bounds. No model, no node, no file read but the tests' own.

use std::time::{Duration, Instant};

use ui::drop::{DropItem, DropKind, Dropped};

use super::*;

fn image(path: &str) -> DropItem {
    DropItem { kind: DropKind::Image, path: Some(path.into()), url: None, text: None }
}

fn link(url: &str) -> DropItem {
    DropItem { kind: DropKind::Link, path: None, url: Some(url.into()), text: None }
}

fn drop_of(items: Vec<DropItem>, at_ms: u64) -> Dropped {
    Dropped { items, at_ms }
}

fn described(d: &Dropped) -> Message {
    let what = |i: &DropItem| i.path.as_ref().map(|p| p.display().to_string()).or_else(|| i.url.clone()).unwrap_or_default();
    Message { lines: d.items.iter().map(|i| format!("- described {}", what(i))).collect(), images: vec![], label: "described".into() }
}

const SHOT: &str = "/tmp/heimdall-drop-reserve-test/Screenshot 01.45.png";

#[test]
fn promised_files_that_land_before_the_live_loop_attaches_are_kept_for_it() {
    let p = Promises::default();
    let t = Instant::now();
    p.promise(11, t);
    let files = drop_of(vec![image("/tmp/a.png")], 11);
    assert_eq!(p.fulfil(&files), Fulfil::Taken, "never the ordinary path: the place is held for them");
    let rx = p.attach(11).expect("promised");
    assert_eq!(rx.try_recv().unwrap(), files, "at once");
    assert_eq!(p.fulfil(&files), Fulfil::Late, "a second landing goes nowhere");
}

#[test]
fn promised_files_that_land_after_the_live_loop_attached_go_to_its_worker() {
    let p = Promises::default();
    p.promise(12, Instant::now());
    let rx = p.attach(12).expect("promised");
    assert!(rx.try_recv().is_err());
    let files = drop_of(vec![image("/tmp/b.png")], 12);
    assert_eq!(p.fulfil(&files), Fulfil::Taken);
    assert_eq!(rx.try_recv().unwrap(), files);
}

#[test]
fn files_landing_after_the_worker_gave_up_are_late_and_go_nowhere() {
    let p = Promises::default();
    p.promise(13, Instant::now());
    let rx = p.attach(13).unwrap();
    p.close(13);
    assert_eq!(p.fulfil(&drop_of(vec![image("/tmp/c.png")], 13)), Fulfil::Late);
    assert!(rx.try_recv().is_err(), "never handed on once given up");
    assert_eq!(p.fulfil(&drop_of(vec![], 13)), Fulfil::Taken, "the island's 'nothing landed' is quiet");
    // The worker itself gone (its receiver dropped) before closing: late too, never a drop of its own.
    p.promise(14, Instant::now());
    drop(p.attach(14).unwrap());
    assert_eq!(p.fulfil(&drop_of(vec![image("/tmp/d.png")], 14)), Fulfil::Late);
}

#[test]
fn only_a_stamped_promise_is_held_and_a_released_one_takes_the_drop_path() {
    let p = Promises::default();
    p.promise(0, Instant::now());
    assert_eq!(p.fulfil(&drop_of(vec![image("/tmp/e.png")], 0)), Fulfil::Ordinary, "no stamp, no place was held");
    assert!(p.attach(0).is_none());
    // Loki's private mode: released, the files already landed are handed back...
    p.promise(16, Instant::now());
    let files = drop_of(vec![image("/tmp/f.png")], 16);
    assert_eq!(p.fulfil(&files), Fulfil::Taken);
    assert_eq!(p.release(16), Some(files.clone()));
    assert!(p.attach(16).is_none());
    // ...and files landing after the release take the drop path, once.
    p.promise(19, Instant::now());
    assert_eq!(p.release(19), None);
    assert!(p.attach(19).is_none(), "no place held for it");
    let later = drop_of(vec![image("/tmp/g.png")], 19);
    assert_eq!(p.fulfil(&later), Fulfil::Ordinary);
    assert_eq!(p.fulfil(&later), Fulfil::Late, "never twice");
}

/// Review 14 Dec: a promise is forgotten after `FORGET`, and a new promise forgets the old ones. Files of a forgotten
/// promise, landing however late, are said on the island and sent nowhere: never taken for a new, unrelated drop.
#[test]
fn files_of_a_forgotten_promise_are_late_never_a_drop_of_their_own() {
    let p = Promises::default();
    let t = Instant::now();
    p.promise(17, t);
    let rx = p.attach(17).unwrap();
    p.close(17);
    drop(rx);
    p.promise(18, t + Duration::from_secs(601));
    assert!(p.attach(17).is_none(), "forgotten after ten minutes");
    assert_eq!(p.fulfil(&drop_of(vec![image("/tmp/h.png")], 17)), Fulfil::Late, "the very late callback goes nowhere");
    assert_eq!(p.fulfil(&drop_of(vec![], 17)), Fulfil::Taken, "and its 'nothing landed' is quiet");
    assert_eq!(p.fulfil(&drop_of(vec![image("/tmp/i.png")], 999)), Fulfil::Late, "a stamp never promised here is no drop either");
    assert!(p.attach(18).is_some(), "the new promise is held");
}

#[test]
fn promised_files_are_described_when_they_land() {
    let p = Promises::default();
    p.promise(30, Instant::now());
    let rx = p.attach(30).unwrap();
    let files = drop_of(vec![image(SHOT)], 30);
    let landing = files.clone();
    let reg: &'static Promises = Box::leak(Box::new(p));
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(reg.fulfil(&landing), Fulfil::Taken);
    });
    let out = await_promised(rx, 30, Instant::now() + Duration::from_secs(2), reg, described);
    let Outcome::Ready(m) = out else { panic!("{out:?}") };
    assert_eq!(m.lines.len(), 1);
}

#[test]
fn promised_files_that_never_land_fail_visibly_by_the_limit_and_later_ones_are_late() {
    let reg: &'static Promises = Box::leak(Box::new(Promises::default()));
    reg.promise(31, Instant::now());
    let rx = reg.attach(31).unwrap();
    let began = Instant::now();
    let out = await_promised(rx, 31, began + Duration::from_millis(150), reg, described);
    assert!(began.elapsed() < Duration::from_millis(400));
    let Outcome::Failed { message, notice } = out else { panic!("{out:?}") };
    assert_eq!(notice, NOT_ARRIVED, "said on the island");
    assert!(message.lines.is_empty() && message.images.is_empty(), "no wake of its own and nothing promised to follow: {message:?}");
    assert_eq!(reg.fulfil(&drop_of(vec![image(SHOT)], 31)), Fulfil::Late, "said on the island, sent nowhere");
    // The island's word that nothing landed: given up at once, not at the limit.
    reg.promise(32, Instant::now());
    let rx = reg.attach(32).unwrap();
    assert_eq!(reg.fulfil(&drop_of(vec![], 32)), Fulfil::Taken);
    let began = Instant::now();
    let out = await_promised(rx, 32, began + Duration::from_secs(5), reg, described);
    assert!(began.elapsed() < Duration::from_secs(1));
    assert!(matches!(out, Outcome::Failed { notice: NOT_ARRIVED, .. }), "{out:?}");
    assert!(not_arrived().lines.is_empty(), "no line and no path for files that never landed");
}
