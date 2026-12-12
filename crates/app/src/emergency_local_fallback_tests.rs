//! ---- night1206 fallback ---- (bug note 2026-12-06T13-26-58 point 3) Relay mode on a local model, against the fake
//! T3: a stall never moves it to the cloud by itself; he is asked once; a wait keeps waiting with no second ask; a yes
//! starts a cloud model now and is remembered, so a later stall falls back without asking.
use super::*;
use super::tests::Lab;
use crate::local_fallback::{KEEP_WAITING, LINE, PREFIX, USE_CLOUD};

const QWEN: &str = "heimdall-custom/qwen-4-35b-8bit";
const CLOUD: [&str; 3] = ["claudeAgent", "codex", "grok"];

/// T3's OpenCode instance with the Custom provider's model, OpenCode's own free model listed first (what a start on
/// the instance's first model would run).
fn opencode() -> Value {
    json!({"providerInstanceId":"opencode","driverKind":"opencode","displayName":"OpenCode","models":[{"id":"opencode/big-pickle"},{"id":QWEN}],"runtimeModes":["full-access"],"constraints":[]})
}
fn local_relay(l: &Lab, cloud_ok: bool) {
    *l.t3.extra.lock().unwrap() = vec![opencode()];
    l.em.set_cloud_fallback(cloud_ok);
    l.em.configure(Options { order: em::default_order(), skip_relay: false, relay_model: Some(QWEN.into()), relay_account: Some("opencode".into()) });
}
/// The local server stalls: every relay thread on OpenCode fails before it answers.
fn stalled_lab(cloud_ok: bool) -> Lab {
    let l = Lab::new(&["opencode"]);
    *l.t3.fail_text.lock().unwrap() = Some("The local server did not answer.".into());
    local_relay(&l, cloud_ok);
    l
}
fn launches(l: &Lab) -> Vec<String> { l.t3.log.lock().unwrap().iter().filter_map(|e| e.strip_prefix("launch:").map(str::to_owned)).collect() }
fn cloud_launched(l: &Lab) -> bool { launches(l).iter().any(|i| CLOUD.contains(&i.as_str())) }
fn asks(l: &Lab) -> usize { l.side.notices.lock().unwrap().iter().filter(|n| n.id.starts_with(PREFIX)).count() }
/// Until the relay acts; a thread on a harness whose sessions carry no thread id acts after a Heimdall tool call.
fn covering(l: &Lab) {
    l.until("the relay acts", |l| {
        if cfg!(feature = "relay-only") && l.em.phase() != Phase::Covering && l.em.state.lock().unwrap().trying.is_some() { let _ = l.call("emergency_status", json!({})); }
        l.em.phase() == Phase::Covering
    });
}

/// morgen, 6 Dec: Qwen through OpenCode stalled and the relay could quietly move on. Now only the local model is tried,
/// he is asked once (card and line), "Keep waiting" keeps waiting: the relaunches try the local model again, nothing
/// else, and the same stall is never asked again.
#[test]
fn a_stalled_local_relay_asks_once_and_a_wait_never_goes_to_the_cloud() {
    let l = stalled_lab(false);
    l.em.choose(true);
    l.until("he is asked", |l| l.card(PREFIX).is_some());
    let (_, options) = l.card(PREFIX).unwrap();
    assert_eq!(options, [USE_CLOUD, KEEP_WAITING]);
    assert!(!cloud_launched(&l), "no cloud harness tried: {:?}", launches(&l));
    assert!(launches(&l).iter().all(|i| i == "opencode"));
    assert_eq!(l.side.said.lock().unwrap().iter().filter(|s| s.as_str() == LINE).count(), 1);
    assert_eq!(l.em.phase(), Phase::NoCover);
    assert!(l.pick(PREFIX, KEEP_WAITING).is_none());
    // The relaunches (300 ms here) try the local model again: still failing, still no cloud, no second card.
    let tried = launches(&l).len();
    l.until("the local model is tried again", |l| launches(l).len() >= tried + 2);
    assert!(!cloud_launched(&l), "{:?}", launches(&l));
    assert_eq!(asks(&l), 1, "one ask per stall");
    assert_eq!(*l.side.remembered.lock().unwrap(), 0, "a wait is not remembered");
    assert!(l.side.notices.lock().unwrap().iter().any(|n| n.text.contains("your local model")), "the waiting line names it");
    // The local server answers again: the relay acts there, and the stall is over.
    l.t3.failing.lock().unwrap().clear();
    covering(&l);
    assert_eq!(l.em.covering_thread().as_deref(), Some("thread-opencode"));
    assert!(!cloud_launched(&l));
    let _ = l.stop.send(true);
}

/// "Use a cloud model": a cloud harness starts now and the yes is handed on to be remembered; the next stall (the
/// setting read back at a start) falls back by itself with no card.
#[test]
fn a_yes_starts_a_cloud_model_now_and_later_stalls_fall_back_without_asking() {
    let l = stalled_lab(false);
    l.em.choose(true);
    l.until("he is asked", |l| l.card(PREFIX).is_some());
    l.pick(PREFIX, USE_CLOUD);
    covering(&l);
    assert!(cloud_launched(&l), "{:?}", launches(&l));
    let thread = l.em.covering_thread().unwrap();
    assert!(CLOUD.iter().any(|i| thread == format!("thread-{i}")), "{thread}");
    assert_eq!(*l.side.remembered.lock().unwrap(), 1, "the yes goes to Settings::local_cloud_fallback");
    assert!(l.em.local_hold.lock().unwrap().cloud_ok());
    assert!(l.card(PREFIX).is_none(), "the card is put away");
    let _ = l.stop.send(true);

    let l = stalled_lab(true);
    l.em.choose(true);
    covering(&l);
    assert_eq!(launches(&l).first().map(String::as_str), Some("opencode"), "the local model first");
    assert!(cloud_launched(&l), "then the cloud, by itself");
    assert_eq!(asks(&l), 0, "never asked once the yes is remembered");
    let _ = l.stop.send(true);
}

/// The chosen local model is what runs: never the instance's first model (OpenCode's own free one) in its place.
#[test]
fn a_local_relay_runs_its_own_model_and_nothing_held_back_starts_without_a_yes() {
    let l = Lab::new(&[]);
    local_relay(&l, false);
    l.em.choose(true);
    covering(&l);
    assert_eq!(launches(&l), ["opencode"]);
    assert_eq!(l.em.state.lock().unwrap().route.as_ref().map(|r| r.model.clone()).as_deref(), Some(QWEN));
    assert_eq!(asks(&l), 0);
    let _ = l.stop.send(true);
}

// The outage (Heimdall T3's harness engine found the relay's runs failing on the local model).
#[cfg(feature = "relay-only")]
mod outage {
    use super::*;
    use t3::harness::RelayDown;

    fn down(at_ms: u64, run: &str) -> RelayDown {
        serde_json::from_value(json!({"at_ms": at_ms, "run": run, "from": {"instance": "opencode", "model": QWEN}, "kind": "failing", "why": "it kept failing", "until_ms": null})).unwrap()
    }
    /// The relay acting on the local model, the engine looking after it; the local model's own check fails.
    fn lab(cloud_ok: bool) -> Lab {
        let l = Lab::new(&[]);
        l.em.test_owned.store(true, Ordering::Release);
        local_relay(&l, cloud_ok);
        l.t3.check_fails.lock().unwrap().insert("opencode".into(), "The local server returned an error.".into());
        l.em.choose(true);
        covering(&l);
        l
    }
    fn tell(l: &Lab, d: RelayDown) { l.em.relay_down(l.em.covering_thread().unwrap(), Some(d)); }
    fn checks(l: &Lab) -> Vec<String> { l.t3.log.lock().unwrap().iter().filter_map(|e| e.strip_prefix("check:").map(str::to_owned)).collect() }
    fn moves(l: &Lab) -> Vec<String> { l.side.moves.lock().unwrap().iter().map(|(_, i)| i.clone()).collect() }
    /// The outage's own route cards (the local ask shares their prefix).
    fn route_cards(l: &Lab) -> usize { l.side.notices.lock().unwrap().iter().filter(|n| n.id.starts_with(crate::emergency_recovery::PREFIX) && !n.id.starts_with(PREFIX)).count() }

    /// Only the local model is checked, he is asked once, nothing moves; after "Keep waiting" the engine's word each
    /// pass asks nothing more and checks no cloud account.
    #[test]
    fn a_local_outage_checks_only_the_local_model_and_asks_once() {
        let l = lab(false);
        tell(&l, down(1, "r1"));
        l.until("he is asked", |l| l.card(PREFIX).is_some());
        assert_eq!(checks(&l), ["opencode"], "no cloud account is checked");
        assert!(moves(&l).is_empty());
        assert_eq!(route_cards(&l), 0, "no card counting down to a cloud model");
        l.pick(PREFIX, KEEP_WAITING);
        for run in ["r2", "r3", "r4"] { tell(&l, down(1, run)); }
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(asks(&l), 1);
        assert!(moves(&l).is_empty() && checks(&l).iter().all(|c| c == "opencode"), "{:?} {:?}", moves(&l), checks(&l));
        let _ = l.stop.send(true);
    }

    /// "Use a cloud model": everything is checked now and the relay goes to the first that works, with no card; with the
    /// yes remembered, the next outage does the same without asking.
    #[test]
    fn a_yes_in_an_outage_moves_to_the_first_cloud_model_that_works_with_no_card() {
        let l = lab(false);
        tell(&l, down(1, "r1"));
        l.until("he is asked", |l| l.card(PREFIX).is_some());
        l.pick(PREFIX, USE_CLOUD);
        l.until("the relay moves", |l| !moves(l).is_empty());
        assert!(CLOUD.contains(&moves(&l)[0].as_str()), "{:?}", moves(&l));
        assert_eq!(route_cards(&l), 0);
        assert_eq!(*l.side.remembered.lock().unwrap(), 1);
        let _ = l.stop.send(true);

        let l = lab(true);
        tell(&l, down(1, "r1"));
        l.until("the relay moves", |l| !moves(l).is_empty());
        assert!(CLOUD.contains(&moves(&l)[0].as_str()));
        assert_eq!((asks(&l), route_cards(&l)), (0, 0), "no question, no countdown");
        let _ = l.stop.send(true);
    }
}
