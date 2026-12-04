//! ---- night1201 network ---- The relay while the internet is down, against the fake T3 (bug note 2026-11-30T16-06-00).
use super::*;
use crate::emergency::tests::Lab;

const MAIN: &str = "claudeAgent";

/// The relay acting on the main account, the engine looking after it.
fn lab() -> Lab {
    let l = Lab::new(&[]);
    l.em.test_owned.store(true, Ordering::Release);
    l.em.configure(Options { order: em::default_order(), skip_relay: false, relay_model: None, relay_account: Some(MAIN.into()) });
    l.em.choose(true);
    l.until("the relay acts", |l| l.em.phase() == Phase::Covering);
    l
}
fn input(l: &Lab, id: &str, kind: &str, text: &str) { (l.em.relay())(Relayed { id: id.into(), kind: kind.into(), text: text.into(), images: vec![] }); }
fn hold(since_ms: u64, back_ms: Option<u64>) -> NetHold { NetHold { run: "r1".into(), since_ms, seen_ms: since_ms, back_ms } }
fn said(l: &Lab) -> Vec<String> { l.side.said.lock().unwrap().clone() }
fn sent(l: &Lab) -> Vec<(String, String)> { l.t3.sent.lock().unwrap().clone() }

/// 30 Nov 15:50-16:02: the relay's runs failed on ENOTFOUND and the user heard "did not answer", saw switch cards, and
/// switched models by hand. Now: one line, every input kept in order (his words and a wake), no card, no account check,
/// no move, nothing sent; once the host answers, one message into the same thread with the drop's times and every kept
/// input with its time, oldest first, and it goes in once however often the engine repeats its word.
#[test]
fn words_are_held_in_order_and_go_into_the_same_thread_once_when_the_network_is_back() {
    let l = lab();
    let thread = l.em.covering_thread().unwrap();
    let before = sent(&l).len();
    let since = agent::now_ms();
    l.em.relay_net(thread.clone(), Some(hold(since, None)));
    l.until("the wait is said", |l| said(l).iter().any(|s| s == network::DOWN_LINE));
    input(&l, "w1", "typed", "Heimdall, check the night pass report");
    input(&l, "n1", "scheduled", "Scheduled wake: look at the training dashboard");
    input(&l, "w2", "typed", "helo");
    // The engine's word comes after every pass: still one line, nothing sent, no card, no check, no move.
    for _ in 0..4 { l.em.relay_net(thread.clone(), Some(hold(since, None))); }
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(said(&l).iter().filter(|s| *s == network::DOWN_LINE).count(), 1, "said once: {:?}", said(&l));
    assert_eq!(said(&l).len(), 1, "nothing else said: {:?}", said(&l));
    assert_eq!(sent(&l).len(), before, "nothing goes into the relay while the network is down");
    assert!(l.em.outage().is_none(), "no outage");
    assert!(l.card(rec::PREFIX).is_none(), "no switch card");
    assert!(!l.t3.log.lock().unwrap().iter().any(|e| e.starts_with("check:")), "no account check");
    assert!(l.side.moves.lock().unwrap().is_empty(), "no move or hop");
    // The host answers.
    let back = agent::now_ms();
    l.em.relay_net(thread.clone(), Some(hold(since, Some(back))));
    l.until("one message goes in", |l| sent(l).len() > before);
    // The engine's next pass may come before it heard: its same word again changes nothing.
    l.em.relay_net(thread.clone(), Some(hold(since, Some(back))));
    l.em.relay_net(thread.clone(), None);
    std::thread::sleep(Duration::from_millis(200));
    let new: Vec<(String, String)> = sent(&l)[before..].to_vec();
    assert_eq!(new.len(), 1, "one message: {new:#?}");
    let (to, text) = &new[0];
    assert_eq!(to, &thread, "into the same relay thread");
    assert!(text.contains("The internet was down from") && text.contains("Check what is already done on disk, then continue."), "{text}");
    let at = |needle: &str| text.find(needle).unwrap_or_else(|| panic!("{needle} missing from {text}"));
    assert!(at("check the night pass report") < at("look at the training dashboard") && at("look at the training dashboard") < at("helo"), "in the order they came: {text}");
    assert_eq!(text.matches("helo").count(), 1, "each once: {text}");
    assert!(text.contains(" at "), "each with its time: {text}");
    assert_eq!(said(&l).iter().filter(|s| *s == network::DOWN_LINE).count(), 1, "not said again on the way back");
    // Nothing is left held, and later words go straight in.
    input(&l, "w3", "typed", "thanks");
    l.until("later words go in as usual", |l| sent(l).iter().any(|(t, m)| t == &thread && m.contains("thanks")));
    let _ = l.stop.send(true);
}

/// The message itself: the failed run's own input first, each with its time, the drop's times; nothing to send when
/// nothing failed and nothing was kept.
#[test]
fn the_held_message_names_the_drop_and_every_input_with_its_time() {
    let r = |id: &str, kind: &str, text: &str| Relayed { id: id.into(), kind: kind.into(), text: text.into(), images: vec![] };
    let items = [r("a", "typed", "first"), r("b", "result", "a task finished: ok"), r("c", "typed", "second")];
    let arrived = std::collections::HashMap::from([("a".to_owned(), 1_000), ("c".to_owned(), 3_000)]);
    let m = network::held_message(&items, &arrived, 500, 4_000, true, None).unwrap();
    assert_eq!((m.id.as_str(), m.kind.as_str()), ("c", network::HELD_KIND), "the newest input's id, so a phone turn's answer is found by it");
    assert!(m.text.starts_with("[Heimdall] The internet was down from"));
    assert!(m.text.find("first").unwrap() < m.text.find("a task finished").unwrap() && m.text.find("a task finished").unwrap() < m.text.find("second").unwrap());
    assert!(network::held_message(&[], &arrived, 500, 4_000, false, None).is_none());
    let alone = network::held_message(&[], &arrived, 500, 4_000, true, None).unwrap();
    assert!(alone.text.contains("continue") && !alone.text.contains("Kept while"), "{}", alone.text);
}

/// Review 1201 #1: only the relay's own provider's host holds its inputs. On 30 Nov Anthropic's DNS failed while Codex
/// and Grok answered; with one watcher on api.anthropic.com every input was held whichever provider the relay was on.
/// Here Antigravity's host is down: a relay on Claude goes on as usual; the same relay on Antigravity keeps the words
/// and says so once, and they go in once its host answers.
#[test]
fn only_the_relays_own_providers_host_holds_its_words() {
    let l = lab();
    let thread = l.em.covering_thread().unwrap();
    let google = |phase: agent::net::Phase| {
        let state = agent::net::State { phase, since_ms: Some(agent::now_ms()), ok_ms: None, drops: 1, ..Default::default() };
        l.em.test_nets.lock().unwrap().insert(agent::net::Provider::Google, state);
    };
    google(agent::net::Phase::Down);
    let on = |instance: &str| l.em.set(|s| s.route = Some(Route { instance: instance.into(), driver: instance.into(), name: instance.into(), model: "m".into() }));
    on(MAIN);
    input(&l, "w1", "typed", "on claude while antigravity is down");
    l.until("words go straight in", |l| sent(l).iter().any(|(t, m)| t == &thread && m.contains("on claude while antigravity")));
    assert!(!said(&l).iter().any(|s| s == network::DOWN_LINE), "nothing held: {:?}", said(&l));
    on("antigravity");
    let before = sent(&l).len();
    input(&l, "w2", "typed", "on antigravity while its host is down");
    l.until("the wait is said", |l| said(l).iter().any(|s| s == network::DOWN_LINE));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(sent(&l).len(), before, "kept, not sent");
    google(agent::net::Phase::Up);
    l.em.relay_net(thread.clone(), None);
    l.until("they go in once the host answers", |l| sent(l).iter().any(|(t, m)| t == &thread && m.contains("on antigravity while its host is down")));
    let _ = l.stop.send(true);
}

// ---- fix1203 net (bug notes 2026-12-03T18-42-21, 2026-12-03T13-16-21, 2026-12-03T13-16-20) ----
/// Anthropic's host as the watcher would see it.
fn anthropic(l: &Lab, phase: agent::net::Phase, episode: Option<agent::net::Episode>) {
    let state = agent::net::State { phase, since_ms: phase.holds().then(agent::now_ms), ok_ms: None, drops: 1, offline: false, episode };
    l.em.test_nets.lock().unwrap().insert(agent::net::Provider::Anthropic, state);
}
fn relay_down(at_ms: u64, run: &str) -> t3::harness::RelayDown {
    serde_json::from_value(json!({"at_ms": at_ms, "run": run, "from": {"instance": MAIN, "model": "claude-opus-5-5"}, "kind": "failing", "why": "it kept failing", "until_ms": null})).unwrap()
}

/// 3 Dec 17:37:28 an account outage opened on "Provider error: Claude API unknown."; at 17:38:12 api.anthropic.com was
/// confirmed down, yet the outage stayed, its card counted down and the relay was switched (Opus -> Sonnet ->
/// Antigravity). Now the open outage becomes the network hold the moment the host is down: card and countdown gone, the
/// account's failed mark gone, the words kept and nothing sent, no move; when the host answers, one message into the
/// same thread.
#[test]
fn an_open_outage_becomes_the_network_hold_when_the_host_is_confirmed_down() {
    let l = lab();
    let thread = l.em.covering_thread().unwrap();
    let at = agent::now_ms();
    // ---- fix1203 review ---- the failing account still fails its check (17:37 on 3 Dec): under load a passing check
    // resumed it in place before the host was confirmed down, a move the test took for a switch.
    l.t3.check_fails.lock().unwrap().insert(MAIN.into(), "Provider error: Claude API unknown.".into());
    l.em.relay_down(thread.clone(), Some(relay_down(at, "r1")));
    l.until("the outage opens", |l| l.em.outage().is_some());
    assert!(l.em.state.lock().unwrap().relay_memory.failed_at(MAIN).is_some(), "the account is marked failed while its host answers");
    // The host is confirmed down: the engine turned its outage into its hold.
    anthropic(&l, agent::net::Phase::Down, None);
    l.em.relay_down(thread.clone(), None);
    l.em.relay_net(thread.clone(), Some(hold(at, None)));
    l.until("the outage closes", |l| l.em.outage().is_none());
    l.until("the wait is said", |l| said(&l).iter().any(|s| s == network::DOWN_LINE));
    assert!(!l.em.state.lock().unwrap().relay_memory.failed_at(MAIN).is_some(), "no failed mark on a network failure");
    let before = sent(&l).len();
    input(&l, "w1", "typed", "are you there");
    for _ in 0..3 { l.em.relay_down(thread.clone(), None); l.em.relay_net(thread.clone(), Some(hold(at, None))); }
    std::thread::sleep(Duration::from_millis(1_500));
    assert_eq!(sent(&l).len(), before, "nothing goes into the dead network");
    assert!(l.em.outage().is_none() && l.side.moves.lock().unwrap().is_empty(), "no switch, no countdown");
    assert!(!said(&l).iter().any(|s| s.contains("witch")), "no switch said: {:?}", said(&l));
    anthropic(&l, agent::net::Phase::Up, None);
    l.em.relay_net(thread.clone(), Some(hold(at, Some(agent::now_ms()))));
    l.until("the held words go into the same thread", |l| sent(l).iter().any(|(t, m)| t == &thread && m.contains("are you there")));
    let _ = l.stop.send(true);
}

/// 12:54:51 on 3 Dec: the relay's ENOTFOUND failure logged "the relay's account fails" while the watcher had confirmed
/// the host down. A relay run that fails while the network is suspect never fails its account: no recovery card, no
/// failed account, no other account tried, and its input is kept for the same thread. (The controller without the
/// engine, so the account path would run if it were taken.)
#[test]
fn a_network_suspect_relay_failure_never_fails_the_account() {
    let l = Lab::new(&[]);
    l.em.configure(Options { order: em::default_order(), skip_relay: false, relay_model: None, relay_account: Some(MAIN.into()) });
    l.em.choose(true);
    l.until("the relay acts", |l| l.em.phase() == Phase::Covering);
    let thread = l.em.covering_thread().unwrap();
    // The watcher is looking (12:54:45): words still go in; the run fails on the drop.
    anthropic(&l, agent::net::Phase::Checking, None);
    *l.t3.fail_text.lock().unwrap() = Some("Provider error: Claude API unknown.".into());
    l.t3.failed_runs.lock().unwrap().push("run-2".into());
    let launches = l.t3.log.lock().unwrap().iter().filter(|e| e.starts_with("launch:")).count();
    input(&l, "w1", "typed", "check the build");
    l.until("it went in", |l| sent(l).iter().any(|(t, m)| t == &thread && m.contains("check the build")));
    std::thread::sleep(Duration::from_millis(800));
    let s = l.em.state.lock().unwrap().clone();
    assert!(s.failed.is_none() && s.cause.is_none() && s.spent.is_empty(), "no failed account: {:?} {:?}", s.failed, s.cause);
    assert_eq!(l.em.phase(), Phase::Covering, "the same relay still covers");
    assert!(l.card(rec::PREFIX).is_none(), "no recovery card");
    assert_eq!(l.t3.log.lock().unwrap().iter().filter(|e| e.starts_with("launch:")).count(), launches, "no other account tried");
    assert!(l.em.open.lock().unwrap().iter().any(|r| r.id == "w1"), "its input is kept for the same thread");
    let _ = l.stop.send(true);
}

/// 13:02:11 on 3 Dec, during the drop: Agent off and on ran the failover list (a new Claude thread, Codex gpt-6-luna,
/// then Antigravity Opus). Now relay mode waits for its own host: nothing launched, nothing else tried, words kept; once
/// the host answers it goes on in the same thread on the same account.
#[test]
fn agent_off_and_on_during_a_drop_resumes_the_same_relay_with_no_failover() {
    let l = lab();
    let thread = l.em.covering_thread().unwrap();
    let launches = |l: &Lab| l.t3.log.lock().unwrap().iter().filter(|e| e.starts_with("launch:")).cloned().collect::<Vec<_>>();
    let first = launches(&l);
    anthropic(&l, agent::net::Phase::DnsStuck, None);
    l.em.choose(false);
    l.until("off", |l| l.em.phase() == Phase::Off);
    l.em.choose(true);
    l.until("it waits for the network", |l| l.em.phase() == Phase::NoCover);
    l.until("the wait is said", |l| said(&l).iter().any(|s| s == network::DOWN_LINE));
    input(&l, "w1", "typed", "still there?");
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(launches(&l), first, "nothing launched while the host does not answer");
    assert!(!sent(&l).iter().any(|(_, m)| m.contains("still there?")), "kept, not sent");
    assert_eq!(said(&l).iter().filter(|s| *s == network::DOWN_LINE).count(), 1, "said once");
    // The host answers: the same thread, the same account; no Codex, no Antigravity.
    l.t3.complete.store(true, Ordering::SeqCst);
    anthropic(&l, agent::net::Phase::Up, None);
    l.until("the relay acts again", |l| l.em.phase() == Phase::Covering);
    assert_eq!(l.em.covering_thread().as_deref(), Some(thread.as_str()), "the same thread");
    assert_eq!(l.em.state.lock().unwrap().route.as_ref().map(|r| r.instance.clone()).as_deref(), Some(MAIN));
    assert_eq!(launches(&l), first, "no new thread and no other app: {:?}", l.t3.log.lock().unwrap());
    l.until("the kept words go in", |l| sent(l).iter().any(|(t, m)| t == &thread && m.contains("still there?")));
    let _ = l.stop.send(true);
}

/// Bug note 2026-12-03T13-16-20: the relay heard "the internet was down from 12:54 to 13:03" (the watcher's first check
/// and its own step); the Mac was offline 12:51:34-12:59:55 and api.anthropic.com answered at 13:04:04. The held
/// message carries the real times.
#[test]
fn the_held_message_carries_the_real_times_of_the_drop() {
    use chrono::TimeZone;
    let t = |h: u32, m: u32, s: u32| chrono::Local.with_ymd_and_hms(2026, 12, 3, h, m, s).single().unwrap().timestamp_millis() as u64;
    let e = agent::net::Episode { from_ms: t(12, 51, 34), offline_ms: Some(t(12, 51, 34)), online_ms: Some(t(12, 59, 55)), stuck_ms: Some(t(13, 0, 5)), back_ms: Some(t(13, 4, 4)) };
    let items = [Relayed { id: "a".into(), kind: "typed".into(), text: "helo".into(), images: vec![] }];
    let m = network::held_message(&items, &Default::default(), t(12, 54, 45), t(13, 4, 10), true, Some(&("api.anthropic.com".into(), e))).unwrap();
    assert!(m.text.contains("12:51") && m.text.contains("12:59") && m.text.contains("13:04"), "{}", m.text);
    assert!(!m.text.contains("12:54"), "not the watcher's first check: {}", m.text);
    assert!(m.text.contains("Check what is already done on disk, then continue.") && m.text.contains("helo"));
}

// ---- fix1203 review ----
/// Review of fix1203 (opus #1, neon #2): Agent on while the watcher has not seen the drop yet. The chosen relay's first
/// run fails with "Provider error: Claude API unknown." and its host is still being checked: no other account or app is
/// tried (13:02 on 3 Dec went Claude, Codex, Antigravity); once the host answers, relay mode starts on the same account.
#[test]
fn a_chosen_relay_whose_first_run_fails_while_its_host_is_checked_tries_no_other_app() {
    let l = Lab::new(&[]);
    l.em.test_owned.store(true, Ordering::Release);
    *l.t3.fail_text.lock().unwrap() = Some("Provider error: Claude API unknown.".into());
    l.t3.failing.lock().unwrap().push(MAIN.into());
    l.t3.hold.store(true, Ordering::SeqCst);
    l.em.configure(Options { order: em::default_order(), skip_relay: false, relay_model: None, relay_account: Some(MAIN.into()) });
    l.em.choose(true);
    let launches = |l: &Lab| l.t3.log.lock().unwrap().iter().filter(|e| e.starts_with("launch:")).cloned().collect::<Vec<_>>();
    l.until("the chosen relay is launched", |l| !launches(l).is_empty());
    // The run fails while the watcher is looking.
    anthropic(&l, agent::net::Phase::Checking, None);
    l.t3.hold.store(false, Ordering::SeqCst);
    l.until("it waits for the network", |l| l.em.phase() == Phase::NoCover);
    std::thread::sleep(Duration::from_millis(network::VERDICT_MS + 400));
    assert_eq!(launches(&l), vec![format!("launch:{MAIN}")], "no other account or app tried");
    assert!(said(&l).iter().any(|s| s == network::DOWN_LINE), "the wait is said: {:?}", said(&l));
    // The host answers and the provider works: relay mode starts on the same account.
    l.t3.failing.lock().unwrap().clear();
    l.t3.complete.store(true, Ordering::SeqCst);
    anthropic(&l, agent::net::Phase::Up, None);
    l.until("the relay acts", |l| l.em.phase() == Phase::Covering);
    assert!(launches(&l).iter().all(|e| e == &format!("launch:{MAIN}")), "only the chosen account: {:?}", launches(&l));
    assert_eq!(l.em.state.lock().unwrap().route.as_ref().map(|r| r.instance.clone()).as_deref(), Some(MAIN));
    let _ = l.stop.send(true);
}

/// Review of fix1203 (neon #2): relay mode with no account named and no relay before: the first of the order (Claude)
/// is waited for while its host's DNS cache is stuck; nothing is launched.
#[test]
fn relay_mode_with_no_account_named_waits_for_the_first_of_the_order() {
    let l = Lab::new(&[]);
    l.em.test_owned.store(true, Ordering::Release);
    anthropic(&l, agent::net::Phase::DnsStuck, None);
    l.em.configure(Options { order: em::default_order(), skip_relay: false, relay_model: None, relay_account: None });
    l.em.choose(true);
    l.until("it waits for the network", |l| said(l).iter().any(|s| s == network::DOWN_LINE));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!l.t3.log.lock().unwrap().iter().any(|e| e.starts_with("launch:")), "nothing launched: {:?}", l.t3.log.lock().unwrap());
    let _ = l.stop.send(true);
}

/// Review of fix1203 (neon #1): the controller turned an outage into a hold before the engine had one (its word that
/// pass is "no hold"). Nothing goes into the dead network on that word; the held words go in once the host answers.
#[test]
fn no_engine_hold_yet_never_releases_held_words_into_a_dead_network() {
    let l = lab();
    let thread = l.em.covering_thread().unwrap();
    anthropic(&l, agent::net::Phase::Down, None);
    let at = agent::now_ms();
    let before = sent(&l).len();
    l.em.relay_down(thread.clone(), Some(relay_down(at, "r1")));
    l.until("the wait is said", |l| said(l).iter().any(|s| s == network::DOWN_LINE));
    input(&l, "w1", "typed", "still down?");
    for _ in 0..3 { l.em.relay_net(thread.clone(), None); }
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(sent(&l).len(), before, "nothing goes into the dead network: {:?}", &sent(&l)[before..]);
    anthropic(&l, agent::net::Phase::Up, None);
    l.em.relay_net(thread.clone(), None);
    l.until("the held words go in", |l| sent(l).iter().any(|(t, m)| t == &thread && m.contains("still down?")));
    let _ = l.stop.send(true);
}

/// Review of fix1203 (neon #1): the engine's hold reaches the controller after the host already answered again: no
/// "network is down" for a drop that is over; the failed run is resumed at once.
#[test]
fn a_hold_heard_after_the_host_answered_again_is_never_announced() {
    let l = lab();
    let thread = l.em.covering_thread().unwrap();
    let at = agent::now_ms();
    let state = agent::net::State { phase: agent::net::Phase::Up, ok_ms: Some(at + 5), drops: 1, ..Default::default() };
    l.em.test_nets.lock().unwrap().insert(agent::net::Provider::Anthropic, state);
    let before = sent(&l).len();
    l.em.relay_net(thread.clone(), Some(hold(at, None)));
    l.until("the failed run is resumed", |l| sent(l).len() > before);
    assert!(!said(&l).iter().any(|s| s == network::DOWN_LINE), "no phantom drop said: {:?}", said(&l));
    let _ = l.stop.send(true);
}

/// Review of fix1203 (opus #5): the Mac's DNS cache stuck on the relay's host for over three minutes (17:51-18:06 on 3
/// Dec): said once that the words are still held, and the one-tap clear offered on the island, once per stuck cache.
#[test]
fn a_dns_cache_stuck_for_minutes_offers_the_one_tap_clear_once() {
    let l = lab();
    let thread = l.em.covering_thread().unwrap();
    let now = agent::now_ms();
    let fresh = agent::net::Episode { from_ms: now - 60_000, stuck_ms: Some(now - 60_000), ..Default::default() };
    anthropic(&l, agent::net::Phase::DnsStuck, Some(fresh));
    l.em.relay_net(thread.clone(), Some(hold(now - 60_000, None)));
    l.until("the wait is said", |l| said(l).iter().any(|s| s == network::DOWN_LINE));
    std::thread::sleep(Duration::from_millis(200));
    let cards = |l: &Lab| l.side.notices.lock().unwrap().iter().filter(|n| n.id.starts_with(crate::dns_clear::CARD_PREFIX)).count();
    assert_eq!(cards(&l), 0, "not after one minute");
    let stuck = agent::net::Episode { from_ms: now - 4 * 60_000, stuck_ms: Some(now - 4 * 60_000), ..Default::default() };
    anthropic(&l, agent::net::Phase::DnsStuck, Some(stuck));
    for _ in 0..3 { l.em.relay_net(thread.clone(), Some(hold(now - 60_000, None))); }
    l.until("the clear is offered", |l| cards(l) == 1);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(cards(&l), 1, "once");
    assert_eq!(said(&l).iter().filter(|s| **s == crate::dns_clear::line()).count(), 1, "said once: {:?}", said(&l));
    let _ = l.stop.send(true);
}

/// Review of fix1203 (neon #6): 17:37:32 on 3 Dec, Antigravity's sign-in failed while the network was down, with no
/// ENOTFOUND in its text. A sign-in outage that comes in during the drop is the network's: no card, no switch, the hold.
#[test]
fn a_sign_in_failure_during_the_drop_is_held_never_an_outage() {
    let l = lab();
    let thread = l.em.covering_thread().unwrap();
    let since = agent::now_ms().saturating_sub(5_000);
    let state = agent::net::State { phase: agent::net::Phase::Down, since_ms: Some(since), drops: 1, ..Default::default() };
    l.em.test_nets.lock().unwrap().insert(agent::net::Provider::Anthropic, state);
    let mut down = relay_down(agent::now_ms(), "r1");
    down.kind = t3::text::Down::SignIn;
    l.em.relay_down(thread.clone(), Some(down));
    l.until("the wait is said", |l| said(l).iter().any(|s| s == network::DOWN_LINE));
    std::thread::sleep(Duration::from_millis(300));
    assert!(l.em.outage().is_none() && l.card(rec::PREFIX).is_none(), "no outage, no card");
    assert!(l.side.moves.lock().unwrap().is_empty(), "no switch");
    let _ = l.stop.send(true);
}

// ---- fix1203 review 2 ----
/// Review 2 (#1): relay mode starts, the chosen Claude's first run fails with "Provider error: Claude API unknown." and
/// the host answers: one provider's transient error. The same thread on the same account is tried again with the
/// engine's backoff; Codex is never tried; once the provider works, relay mode goes on in that thread.
#[test]
fn a_chosen_relays_transient_start_failure_with_its_host_up_is_retried_in_the_same_thread() {
    let l = Lab::new(&[]);
    l.em.test_owned.store(true, Ordering::Release);
    *l.t3.fail_text.lock().unwrap() = Some("Provider error: Claude API unknown.".into());
    l.t3.failing.lock().unwrap().push(MAIN.into());
    l.em.configure(Options { order: em::default_order(), skip_relay: false, relay_model: None, relay_account: Some(MAIN.into()) });
    l.em.choose(true);
    let launches = |l: &Lab| l.t3.log.lock().unwrap().iter().filter(|e| e.starts_with("launch:")).cloned().collect::<Vec<_>>();
    let into_thread = |l: &Lab| sent(l).iter().filter(|(t, _)| t == &format!("thread-{MAIN}")).count();
    l.until("tried again in the same thread", |l| into_thread(l) >= 2);
    assert_eq!(launches(&l), vec![format!("launch:{MAIN}")], "one thread, no other app");
    l.t3.failing.lock().unwrap().clear();
    l.t3.complete.store(true, Ordering::SeqCst);
    l.until("the relay acts", |l| l.em.phase() == Phase::Covering);
    assert_eq!(l.em.covering_thread().as_deref(), Some(format!("thread-{MAIN}").as_str()), "the same thread");
    assert_eq!(launches(&l), vec![format!("launch:{MAIN}")], "no new thread, no other app");
    let _ = l.stop.send(true);
}

/// Review 2 (#1): only a provider that keeps failing to start for the engine's whole limit (10 minutes; shorter here)
/// with its host up lets the start go on down the list.
#[test]
fn a_start_that_keeps_failing_for_the_limit_goes_on_down_the_list() {
    let l = Lab::new(&[]);
    l.em.test_owned.store(true, Ordering::Release);
    *l.t3.fail_text.lock().unwrap() = Some("Provider error: Claude API unknown.".into());
    l.t3.failing.lock().unwrap().push(MAIN.into());
    l.t3.complete.store(true, Ordering::SeqCst);
    l.em.configure(Options { order: em::default_order(), skip_relay: false, relay_model: None, relay_account: Some(MAIN.into()) });
    let started = std::time::Instant::now();
    l.em.choose(true);
    let others = |l: &Lab| l.t3.log.lock().unwrap().iter().filter(|e| e.starts_with("launch:") && **e != format!("launch:{MAIN}")).count();
    l.until("another relay is tried", |l| others(l) > 0);
    assert!(started.elapsed() >= Duration::from_millis(network::START_FAIL_LIMIT_MS), "not before the limit: {:?}", started.elapsed());
    let _ = l.stop.send(true);
}

/// Review 2 (#2): only his words are held (no relay run failed; the engine has no hold) while the Mac's DNS cache is
/// stuck on the relay's host for minutes: the one-tap clear is offered all the same.
#[test]
fn held_words_alone_with_a_stuck_dns_cache_offer_the_clear() {
    let l = lab();
    let thread = l.em.covering_thread().unwrap();
    let now = agent::now_ms();
    let stuck = agent::net::Episode { from_ms: now - 4 * 60_000, stuck_ms: Some(now - 4 * 60_000), ..Default::default() };
    anthropic(&l, agent::net::Phase::DnsStuck, Some(stuck));
    input(&l, "w1", "typed", "are you there");
    l.until("the wait is said", |l| said(l).iter().any(|s| s == network::DOWN_LINE));
    l.em.relay_net(thread.clone(), None);
    l.until("the clear is offered", |l| l.side.notices.lock().unwrap().iter().any(|n| n.id.starts_with(crate::dns_clear::CARD_PREFIX)));
    let _ = l.stop.send(true);
}

/// Final check of the 3 Dec fix pass: under load the failed account's own check came back "can't reach the internet"
/// before the watcher confirmed the host down, and the card said "In a minute I'll switch to codex-a". A failed
/// account whose check cannot reach its host is the network's: what passed is offered on a standing card, never
/// counted down to, and no switch is said or made.
#[test]
fn a_failed_account_whose_check_cannot_reach_its_host_never_counts_down_to_a_switch() {
    let l = lab();
    let thread = l.em.covering_thread().unwrap();
    l.t3.check_fails.lock().unwrap().insert(MAIN.into(), "API Error: Can't reach the API server (ENOTFOUND)".into());
    l.em.relay_down(thread.clone(), Some(relay_down(agent::now_ms(), "r1")));
    l.until("the outage opens", |l| l.em.outage().is_some());
    l.until("a card shows", |l| l.card(rec::PREFIX).is_some());
    // Longer than the countdown (1.5 s in tests): it would have moved by now.
    std::thread::sleep(Duration::from_millis(2_500));
    assert!(l.side.moves.lock().unwrap().is_empty(), "no move, so no countdown ran");
    assert!(!said(&l).iter().any(|s| s.contains("witch")), "no switch said: {:?}", said(&l));
    let _ = l.stop.send(true);
}

/// Review of the 3 Dec fixes: a weak link or a swallowed connection makes the failed account's own check hang, not
/// fail fast. While it runs, and once it timed out, nothing counts down to a switch: another account that passed is
/// offered on a standing card only.
#[test]
fn a_failed_account_whose_check_hangs_never_counts_down_to_a_switch() {
    let l = lab();
    let thread = l.em.covering_thread().unwrap();
    l.t3.check_hangs.lock().unwrap().push(MAIN.into());
    l.em.relay_down(thread.clone(), Some(relay_down(agent::now_ms(), "r1")));
    l.until("the outage opens", |l| l.em.outage().is_some());
    // The check limit (1.5 s in tests) plus the countdown (1.5 s): a switch would have been made by now.
    std::thread::sleep(Duration::from_millis(4_500));
    assert!(l.side.moves.lock().unwrap().is_empty(), "no move, so no countdown ran");
    assert!(!said(&l).iter().any(|s| s.contains("witch")), "no switch said: {:?}", said(&l));
    let _ = l.stop.send(true);
}
