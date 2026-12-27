//! The relay's outage against a fake T3 and fake sign-ins (bug note 2026-11-29T07-16-27).
use super::*;
use crate::emergency::tests::{Lab, FakeSide};
use std::sync::atomic::AtomicBool;

const MAIN: &str = "claudeAgent";
const TWO: &str = "claudeAgent_claude_code_2";
const EXPIRED: &str = "Claude could not authenticate. For subscription login, run `claude auth login` and sign in again.";

/// A sign-in that ends as told, or waits for its cancel.
#[derive(Default)]
pub struct FakeLogins { pub ends: Mutex<Option<std::result::Result<(), String>>>, pub asked: Mutex<Vec<String>>, pub cancelled: Mutex<u32> }
impl crate::account_watch::Accounts for FakeLogins {
    fn login(&self, instance: &str, cancel: &AtomicBool) -> std::result::Result<(), String> {
        self.asked.lock().unwrap().push(instance.into());
        let began = std::time::Instant::now();
        loop {
            if cancel.load(Ordering::Acquire) { *self.cancelled.lock().unwrap() += 1; return Err(CANCELLED.into()); }
            if let Some(end) = self.ends.lock().unwrap().clone() { return end; }
            assert!(began.elapsed() < Duration::from_secs(10), "the sign-in was never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn down(at_ms: u64, instance: &str, kind: &str, run: &str) -> RelayDown {
    serde_json::from_value(json!({"at_ms": at_ms, "run": run, "from": {"instance": instance, "model": "claude-a"}, "kind": kind, "why": "its account failed", "until_ms": null})).unwrap()
}
fn account(instance: &str, name: &str, driver: &str, model: &str) -> Value {
    json!({"providerInstanceId": instance, "driverKind": driver, "displayName": name, "models": [{"id": model}], "constraints": []})
}
/// The relay acting on `instance`, the engine looking after it, T3 listing both Claude accounts, Codex, Grok and Antigravity.
fn lab(instance: &str) -> Lab {
    let l = Lab::new(&[]);
    l.em.test_owned.store(true, Ordering::Release);
    *l.t3.extra.lock().unwrap() = vec![account(TWO, "Claude code 2", "claudeAgent", "claude-a"), account("antigravity", "Antigravity", "antigravity", "gemini-4")];
    // The failed account's own check fails too, unless a test says otherwise.
    l.t3.check_fails.lock().unwrap().insert(instance.into(), EXPIRED.into());
    l.em.configure(Options { order: em::default_order(), skip_relay: false, relay_model: None, relay_account: Some(instance.into()) });
    l.em.choose(true);
    l.until("the relay acts", |l| l.em.phase() == Phase::Covering);
    l
}
fn thread(l: &Lab) -> String { l.em.covering_thread().unwrap() }
fn tell(l: &Lab, d: Option<RelayDown>) { l.em.relay_down(thread(l), d); }
fn input(l: &Lab, id: &str, kind: &str, text: &str) { (l.em.relay())(Relayed { id: id.into(), kind: kind.into(), text: text.into(), images: vec![] }); }
fn said(side: &FakeSide) -> String { side.said.lock().unwrap().join("\n") }
fn checks(l: &Lab) -> Vec<String> { l.t3.log.lock().unwrap().iter().filter_map(|e| e.strip_prefix("check:").map(str::to_owned)).collect() }
fn moves(l: &Lab) -> Vec<String> { l.side.moves.lock().unwrap().iter().map(|(_, i)| i.clone()).collect() }
fn open_card(l: &Lab) -> Vec<String> { l.until("the card is open", |l| l.card(rec::PREFIX).is_some()); l.card(rec::PREFIX).unwrap().1 }
/// night1130 relay-switch: a pick in another app opens a new relay thread, which takes over by checking in.
fn hopped(l: &Lab, instance: &str) {
    let to = format!("thread-{instance}");
    l.until("the new thread takes over", |l| {
        if l.em.state.lock().unwrap().trying.as_ref().is_some_and(|(t, _)| *t == to) { let _ = l.call("islands_list", json!({})); }
        l.em.covering_thread().as_deref() == Some(to.as_str())
    });
}
fn spend(l: &Lab, instances: &[&str], reset_ms: u64) {
    let spent = routing::Quota { weekly: routing::Window { used_pct: Some(100.0), reset_ms: Some(reset_ms) }, ..Default::default() };
    for i in instances { l.t3.quotas.lock().unwrap().insert(i.to_string(), spent.clone()); }
}

/// This morning: main spent until Monday, the second account's sign-in fails. Codex, Grok and Antigravity are checked,
/// main is not, nor the account whose sign-in is gone (night1130: no retry there); the card comes with those that
/// passed and the sign-in, every check's thread is archived, and it is said. A pick in another app opens a new thread.
#[test]
fn this_morning_the_card_offers_codex_grok_and_antigravity_and_says_so() {
    let l = lab(TWO);
    spend(&l, &[MAIN], agent::now_ms() + 30 * 3_600_000);
    tell(&l, Some(down(1, TWO, "sign_in", "r1")));
    let card = open_card(&l);
    assert_eq!(card.len(), 4);
    assert!(card[0].starts_with("Codex") && card[1].starts_with("Grok") && card[2].starts_with("Antigravity") && card[3] == "Sign in again", "{card:?}");
    let mut seen = checks(&l);
    seen.sort();
    assert_eq!(seen, ["antigravity", "codex", "grok"], "never the spent one, nor the gone one");
    l.until("every check's thread is archived", |l| ["antigravity", "codex", "grok"].iter().all(|i| l.t3.log.lock().unwrap().contains(&format!("archive:check-{i}"))));
    let line = said(&l.side);
    assert!(line.contains("Claude code 2: sign-in failed.") && line.contains("In a minute I'll switch to") && line.contains("Codex"), "{line}");
    // The engine's word comes each pass: one scan, one line, one card.
    for _ in 0..5 { tell(&l, Some(down(1, TWO, "sign_in", "r2"))); }
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!((checks(&l).len(), l.side.said.lock().unwrap().len()), (3, 1));
    // His words meanwhile are kept for the new thread.
    input(&l, "w1", "typed", "Heimdall, what the fuck?");
    // A click moves it there: a new thread on Grok (night1130 relay-switch).
    l.pick(rec::PREFIX, "Grok");
    l.until("the move is asked for", |l| moves(l) == ["grok"]);
    assert!(l.card(rec::PREFIX).is_none());
    hopped(&l, "grok");
    l.until("the switch is said", |l| said(&l.side).contains("Switched to grok-a on Grok."));
    assert!(l.em.outage().is_none());
    l.until("his words go into the new thread, marked", |l| l.t3.sent.lock().unwrap().iter().any(|(t, m)| t == "thread-grok" && m.contains("what the fuck?") && m.contains("while you were down")));
    assert!(!l.t3.sent.lock().unwrap().iter().any(|(t, _)| t == "thread-claudeAgent_claude_code_2"), "nothing goes into the dead thread");
    let _ = l.stop.send(true);
}

#[test]
fn a_spoken_name_is_the_pick_and_nothing_else_is_guessed() {
    let route = |i: &str, n: &str, m: &str| { let r = Route { instance: i.into(), driver: i.into(), name: n.into(), model: m.into() }; rec::Choice { label: r.label(), description: None, pick: Pick::Route(r) } };
    let both = vec![route(MAIN, "Claude", "claude-opus-5-5"), route(TWO, "Claude code 2", "claude-opus-5-5"), route("codex", "Codex", "gpt-6")];
    for (words, want) in [("Codex.", Some("Codex · gpt-6")), ("Heimdall, switch to Codex please", Some("Codex · gpt-6")), ("Codex please", Some("Codex · gpt-6")),
        ("Przełącz na Codexa", Some("Codex · gpt-6")), ("weź Codex", Some("Codex · gpt-6")), ("użyj konto Codex", Some("Codex · gpt-6")), ("Claude code two", Some("Claude code 2 · Opus 5.5")),
        ("use the main Claude account", Some("Claude · Opus 5.5")), ("Claude", None), ("not Codex", None), ("what about Codex?", None), ("Use Codex for the report", None),
        ("we use Codex", None), ("I go with Codex on it", None), ("Codex just over it", None), ("nie bierz Codex", None), ("switch", None), ("Grok", None)] {
        assert_eq!(named(words, &both).as_deref(), want, "{words}");
    }
    assert_eq!(named("Claude", &both[1..]).as_deref(), Some("Claude code 2 · Opus 5.5"));
    // A sign-in never by voice; the rest only by its whole label.
    let r = Route { instance: TWO.into(), driver: "claudeAgent".into(), name: "Claude code 2".into(), model: "m".into() };
    let other = |label: &str, pick: Pick| rec::Choice { label: label.into(), description: None, pick };
    let rest = [other("Sign in again", Pick::SignIn(r)), other("Wait for Claude code 2 · m", Pick::Wait), other(FORCE, Pick::Force), other(MORE, Pick::More)];
    for (words, want) in [("sign in again", None), ("log in", None), ("wait", None), ("wait for it", Some("Wait for Claude code 2 · m")), ("wait for Claude code 2 m", Some("Wait for Claude code 2 · m")),
        ("move", None), ("anyway", None), ("Move anyway.", Some(FORCE)), ("more", None), ("more choices", Some(MORE))] {
        assert_eq!(named(words, &rest).as_deref(), want, "{words}");
    }
    // Only a turn that is one line of his, with no image, can be a pick; anything more is kept whole.
    let image = agent::protocol::Attachment { media_type: "image/png".into(), bytes: vec![1] };
    let turn = |kind: &str, text: &str, images: Vec<agent::protocol::Attachment>| words_of(&Relayed { id: "w".into(), kind: kind.into(), text: text.into(), images });
    assert_eq!(turn("wake", "Transcript:\n[07:04:09 Mic · User] Codex", vec![]).as_deref(), Some("Codex"));
    assert_eq!(turn("wake", "Transcript:\n[07:04:01 Mic · User] what now\n[07:04:09 Mic · User] Codex", vec![]), None);
    assert_eq!(turn("wake", "Transcript:\n[07:04:09 Mic · User] Codex", vec![image]), None);
    assert_eq!(turn("wake", "Transcript:\n[07:04:10 Call · Guest] Grok", vec![]), None);
    assert_eq!(turn("typed", "[Heimdall typed message]\nCodex\nand the plan", vec![]), None);

    let l = lab(TWO);
    tell(&l, Some(down(1, TWO, "ended", "r1")));
    let card = open_card(&l);
    assert!(!card.contains(&"Sign in again".to_string()), "a sign-in does not bring a subscription back: {card:?}");
    assert!(!l.em.spoken("what about Grok?"));
    // Typed: the pick is taken and never replayed; other words are kept.
    input(&l, "t1", "typed", "[Heimdall typed message]\nWhat is on tonight?");
    input(&l, "t2", "typed", "[Heimdall typed message]\nGrok");
    l.until("the move is asked for", |l| moves(l) == ["grok"]);
    hopped(&l, "grok");
    l.until("the kept words go in", |l| l.t3.sent.lock().unwrap().iter().any(|(_, m)| m.contains("What is on tonight?")));
    std::thread::sleep(Duration::from_millis(100));
    assert!(!l.t3.sent.lock().unwrap().iter().any(|(_, m)| m.trim_end().ends_with("Grok")), "a pick is answered, not replayed");
    let _ = l.stop.send(true);
}

/// More than fit on one card: each is one click on "More choices" away, or its name.
#[test]
fn no_choice_that_passed_is_out_of_reach() {
    let l = lab(TWO);
    tell(&l, Some(down(1, TWO, "sign_in", "r1")));
    let first = open_card(&l);
    assert_eq!((first.len(), first[2].as_str(), first[3].as_str()), (4, "Sign in again", MORE), "{first:?}");
    let id = l.card(rec::PREFIX).unwrap().0;
    l.pick(rec::PREFIX, MORE);
    l.until("the next page", |l| l.card(rec::PREFIX).is_some_and(|(i, c)| i == id && c != first));
    let second = l.card(rec::PREFIX).unwrap().1;
    let all: HashSet<&str> = first.iter().chain(&second).filter(|c| ![MORE, "Sign in again"].contains(&c.as_str())).map(|c| c.split(" ·").next().unwrap()).collect();
    assert_eq!(all, HashSet::from(["Claude", "Codex", "Grok", "Antigravity"]));
    assert_eq!(l.side.said.lock().unwrap().len(), 1, "a page is not said again");
    // The first page's choice, by name, from the second.
    let name = first[0].split(" ·").next().unwrap().to_owned();
    assert!(l.em.spoken(&name));
    l.until("the move is asked for", |l| moves(l).len() == 1);
    let _ = l.stop.send(true);
}

#[test]
fn unanswered_it_goes_to_the_first_that_passed_and_never_signs_in() {
    let l = lab(TWO);
    spend(&l, &[MAIN], agent::now_ms() + 3_600_000);
    l.t3.check_fails.lock().unwrap().insert("codex".into(), "401 Unauthorized".into());
    l.t3.check_hangs.lock().unwrap().push("antigravity".into());
    tell(&l, Some(down(1, TWO, "sign_in", "r1")));
    let card = open_card(&l);
    assert!(card[0].starts_with("Grok") && card[1] == "Sign in again" && card[2].starts_with("Wait for"), "{card:?}");
    l.until("the countdown moves it", |l| moves(l) == ["grok"]);
    assert!(l.side.logins.asked.lock().unwrap().is_empty());
    l.until("the hung check is archived too", |l| l.t3.log.lock().unwrap().contains(&"archive:check-antigravity".into()));
    let _ = l.stop.send(true);
}

/// A pick that passed its check but fails the move drops out, and the card is offered again from the same scan; the
/// countdown then never goes back to it. night1130 relay-switch (bug note 2026-11-30T07-24-00 item 3): a blank check
/// passing later does not bring it back either.
#[test]
fn a_pick_that_fails_drops_out_and_the_card_is_offered_again() {
    // In place (the same app): the engine says the move failed.
    let l = lab(TWO);
    tell(&l, Some(down(1, TWO, "quota", "r1")));
    open_card(&l);
    assert!(l.side.spent.lock().unwrap().iter().any(|(i, _)| i == TWO), "background helpers leave it too");
    let scanned = checks(&l).len();
    l.pick(rec::PREFIX, "Claude ·");
    l.until("the move is asked for", |l| moves(l) == [MAIN]);
    let mut d = down(1, TWO, "quota", "r1");
    d.busy = true;
    tell(&l, Some(d.clone()));
    std::thread::sleep(Duration::from_millis(100));
    assert!(l.card(rec::PREFIX).is_none(), "nothing while the move is checked");
    d.busy = false;
    d.failed.insert(MAIN.into(), agent::now_ms());
    tell(&l, Some(d));
    let again = open_card(&l);
    assert!(!again.iter().any(|c| c.starts_with("Claude ·")), "{again:?}");
    assert!(said(&l.side).contains("Claude didn't take over."));
    assert_eq!(checks(&l).len(), scanned, "from the same scan");
    l.until("the countdown goes elsewhere", |l| moves(l).len() == 2);
    assert_ne!(moves(&l)[1], MAIN);
    let _ = l.stop.send(true);

    // In a new thread (another app): its run fails; the card again without it, and a later check that passes is no
    // reason to offer it again.
    let l = lab(TWO);
    for i in [MAIN, "grok", "antigravity"] { l.t3.check_fails.lock().unwrap().insert(i.into(), "run failed".into()); }
    tell(&l, Some(down(1, TWO, "quota", "r1")));
    assert!(open_card(&l)[0].starts_with("Codex"));
    l.t3.hop_fails.lock().unwrap().push("codex".into());
    assert!(l.em.spoken("Codex"));
    l.until("said", |l| said(&l.side).contains("Codex didn't take over."));
    l.until("archived", |l| l.t3.log.lock().unwrap().contains(&"archive:thread-codex".into()));
    assert_eq!(l.em.covering_thread().as_deref(), Some("thread-claudeAgent_claude_code_2"), "the old thread is still the relay");
    let card = open_card(&l);
    assert!(!card.iter().any(|c| c.starts_with("Codex")), "{card:?}");
    // A new scan: Codex's blank check passes, and it is still not offered.
    let scans = checks(&l).len();
    l.pick(rec::PREFIX, RECHECK);
    l.until("checked again", |l| checks(l).len() > scans && !l.em.outage().unwrap().card.is_none());
    std::thread::sleep(Duration::from_millis(300));
    assert!(checks(&l).iter().filter(|c| *c == "codex").count() >= 2);
    let card = open_card(&l);
    assert!(!card.iter().any(|c| c.starts_with("Codex")), "{card:?}");
    assert_eq!(moves(&l), ["codex"]);
    let _ = l.stop.send(true);
}

/// Quota at zero on both Claude accounts and nothing else signed in: every instance named, once; his next words are
/// kept, and the first one that works later is offered.
#[test]
fn with_nothing_working_it_says_so_once_keeps_his_words_and_offers_the_first_that_works() {
    let l = lab(TWO);
    spend(&l, &[MAIN], agent::now_ms() + 3 * 3_600_000);
    for i in ["codex", "grok", "antigravity"] { l.t3.check_fails.lock().unwrap().insert(i.into(), "Error: 401 Unauthorized, please log in".into()); }
    tell(&l, Some(down(1, TWO, "quota", "r1")));
    let card = open_card(&l);
    assert_eq!(card, [RECHECK]);
    let line = said(&l.side);
    for part in ["Nothing else works", "Claude out of quota until", "Codex sign-in failed", "Grok sign-in failed", "Antigravity sign-in failed", "sign in to the Codex or Grok or Antigravity app", "the first quota is back at", "I keep everything"] {
        assert!(line.contains(part), "{part}: {line}");
    }
    let n = l.side.notices.lock().unwrap().iter().rev().find(|n| n.id.starts_with(rec::PREFIX)).cloned().unwrap();
    let Some(ui::agent_notice::NoticeAction::Ask { questions, .. }) = &n.action else { panic!() };
    assert!(n.text.starts_with("Nothing works now. Your words are kept. First quota back at ") && n.text.ends_with('.'), "whole: {}", n.text);
    assert_eq!(questions[0].context.as_deref(), Some("Or sign in to Codex or Grok or Antigravity."));
    assert!(matches!(n.action, Some(ui::agent_notice::NoticeAction::Ask { countdown: false, expires_ms, .. }) if expires_ms > agent::now_ms() + 86_400_000), "it stays");
    l.until("it looks again by itself", |l| checks(l).len() >= 6);
    let lines = l.side.said.lock().unwrap().clone(); // not locked while a failure is printed
    assert_eq!(lines.len(), 1, "the same is not said again by itself: {lines:?}");
    std::thread::sleep(Duration::from_millis(RECHECK_MS + 100));
    input(&l, "w1", "wake", "[06:15:00 Mic · User] can you change the resolution");
    l.until("he speaks, so he hears it again", |l| l.side.said.lock().unwrap().len() == 2);
    assert!(!l.t3.sent.lock().unwrap().iter().any(|(_, m)| m.contains("resolution")), "nothing goes into a dead relay");
    // Grok works again: offered, and taken by the countdown.
    l.t3.check_fails.lock().unwrap().remove("grok");
    l.until("it is offered", |l| l.card(rec::PREFIX).is_some_and(|(_, c)| c.iter().any(|x| x.starts_with("Grok"))));
    l.until("the move is asked for", |l| moves(l) == ["grok"]);
    hopped(&l, "grok");
    l.until("his words go in", |l| l.t3.sent.lock().unwrap().iter().any(|(t, m)| t == "thread-grok" && m.contains("resolution")));
    let _ = l.stop.send(true);
}

/// T3's list could not be read: never "nothing else works".
#[test]
fn an_unread_list_is_never_called_nothing_left() {
    let l = lab(TWO);
    l.t3.no_catalog.store(true, Ordering::SeqCst);
    tell(&l, Some(down(1, TWO, "sign_in", "r1")));
    assert_eq!(open_card(&l), ["Sign in again", RECHECK]);
    assert!(said(&l.side).contains("I don't know yet what else works") && !said(&l.side).contains("Nothing else"), "{}", said(&l.side));
    let _ = l.stop.send(true);
}

#[test]
fn signing_in_again_works_fails_or_is_cancelled_and_only_on_his_pick() {
    let l = lab(TWO);
    let logins = l.side.logins.clone();
    tell(&l, Some(down(1, TWO, "sign_in", "r1")));
    open_card(&l);
    assert!(logins.asked.lock().unwrap().is_empty());
    // Cancelled: the choices come back, and no failure is said.
    assert!(!l.em.spoken("sign in again"), "a click only");
    l.pick(rec::PREFIX, "Sign in again");
    l.until("it runs", |l| l.side.logins.asked.lock().unwrap().len() == 1 && l.card(rec::PREFIX).is_some_and(|(_, c)| c.contains(&CANCEL.to_string())));
    assert_eq!(*logins.asked.lock().unwrap(), [TWO]);
    std::thread::sleep(Duration::from_millis(rec::COUNTDOWN_MS + 100));
    assert!(moves(&l).is_empty(), "the countdown waits for a sign-in he began");
    l.pick(rec::PREFIX, CANCEL);
    l.until("cancelled", |l| *l.side.logins.cancelled.lock().unwrap() == 1);
    l.until("the choices are back", |l| l.card(rec::PREFIX).is_some_and(|(_, c)| c.contains(&"Sign in again".to_string())));
    assert!(!said(&l.side).contains("didn't work"));
    // Closing its card is the same: nothing is left without a card.
    l.pick(rec::PREFIX, "Sign in again");
    l.until("it runs again", |l| l.card(rec::PREFIX).is_some_and(|(_, c)| c.contains(&CANCEL.to_string())));
    l.em.answer(&l.card(rec::PREFIX).unwrap().0, "");
    l.until("cancelled", |l| *l.side.logins.cancelled.lock().unwrap() == 2);
    l.until("the choices are back", |l| l.card(rec::PREFIX).is_some_and(|(_, c)| c.contains(&"Sign in again".to_string())));
    // Failed: said, and the choices come back.
    *logins.ends.lock().unwrap() = Some(Err("it ended without signing in".into()));
    l.pick(rec::PREFIX, "Sign in again");
    l.until("said", |l| said(&l.side).contains("The sign-in to Claude code 2 didn't work."));
    l.until("the choices are back", |l| l.card(rec::PREFIX).is_some_and(|(_, c)| c.contains(&"Sign in again".to_string())));
    // Signed in, but the account still fails its check.
    *logins.ends.lock().unwrap() = Some(Ok(()));
    l.t3.check_fails.lock().unwrap().insert(TWO.into(), EXPIRED.into());
    l.pick(rec::PREFIX, "Sign in again");
    l.until("said", |l| said(&l.side).contains("it still doesn't work: sign-in failed"));
    l.until("the choices are back", |l| l.card(rec::PREFIX).is_some_and(|(_, c)| c.contains(&"Sign in again".to_string())));
    assert!(moves(&l).is_empty());
    // Signed in and checked: resumed where it is.
    l.t3.check_fails.lock().unwrap().clear();
    l.pick(rec::PREFIX, "Sign in again");
    l.until("resumed on its own account", |l| moves(l) == [TWO]);
    tell(&l, None);
    l.until("said", |l| said(&l.side).contains("works again; carrying on."));
    let _ = l.stop.send(true);
}

/// 06:15, 06:16 and 07:04: what went into failed runs and what was held both go in once, in order, with their times,
/// also over a restart; what the move itself continues does not.
#[test]
fn everything_unanswered_is_replayed_once_in_order_over_a_restart() {
    let l = lab(TWO);
    // The brief's own run ends first; then each input goes into a run that fails before the engine looks.
    l.t3.complete.store(true, Ordering::SeqCst);
    l.until("the brief's run ended", |l| l.em.runs.load(Ordering::Acquire) == 0);
    *l.t3.fail_text.lock().unwrap() = Some(EXPIRED.into());
    l.t3.failed_runs.lock().unwrap().push("run-2".into());
    for (id, text) in [("a", "first words"), ("b", "second words"), ("c", "third words")] {
        input(&l, id, "typed", text);
        l.until("left unanswered", |l| l.em.stranded.lock().unwrap().contains(&id.to_string()));
    }
    // T3 gave each its own run (the fake names one for all); the newest is the one the move continues.
    for (id, run) in [("a", "r-a"), ("b", "r-b"), ("c", "r-c")] { l.em.open_runs.lock().unwrap().insert(id.into(), Some(run.into())); }
    tell(&l, Some(down(1, TWO, "sign_in", "r-c")));
    open_card(&l);
    input(&l, "d", "typed", "fourth words");
    input(&l, "n", "result", "a task finished");
    input(&l, "stop-1", "stop", "Stop");
    let saved = || std::fs::read_to_string(l.data.join(em::DIR).join(HELD_FILE)).unwrap_or_default();
    l.until("all of it is on disk", |_| ["first words", "second words", "third words", "fourth words", "a task finished"].iter().all(|w| saved().contains(w)));
    // A restart, two hours later.
    let kept = saved();
    let state = std::fs::read(l.data.join(em::DIR).join("state.json")).unwrap();
    let _ = l.stop.send(true);
    std::thread::sleep(Duration::from_millis(200));
    let mut v: Value = serde_json::from_str(&kept).unwrap();
    v["saved_ms"] = json!(agent::now_ms() - 2 * 3_600_000);
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("data").join(em::DIR);
    std::fs::create_dir_all(&to).unwrap();
    std::fs::write(to.join(HELD_FILE), v.to_string()).unwrap();
    std::fs::write(to.join("state.json"), state).unwrap();
    drop(l);
    let l = Lab::at(dir, &[]);
    l.t3.complete.store(true, Ordering::SeqCst);
    l.em.resume();
    l.until("kept over the restart", |l| l.em.unanswered().len() == 3 && l.em.outage().is_some());
    assert!(l.t3.sent.lock().unwrap().is_empty(), "nothing goes into the dead relay at the start");
    tell(&l, Some(down(1, TWO, "sign_in", "r-c")));
    open_card(&l);
    // The move (in place, the same app): its run continues r-c, so "third words" is its to answer.
    l.pick(rec::PREFIX, "Claude ·");
    l.until("the move is asked for", |l| moves(l) == [MAIN]);
    l.em.follow_moved(thread(&l), Some("moved-run".into()), Some("r-c".into()), MAIN.into(), "claude-a".into());
    l.until("it took over its failed run's input", |l| !l.em.unanswered().iter().any(|(r, _)| r.id == "c"));
    assert!(l.t3.sent.lock().unwrap().is_empty(), "nothing before its tools are checked");
    tell(&l, None);
    tell(&l, None);
    // ---- fix1203 ux ---- (bug note 2026-12-03T18-42-24-2) all of it in one message, in order, each marked.
    l.until("the rest goes in", |l| !l.t3.sent.lock().unwrap().is_empty());
    std::thread::sleep(Duration::from_millis(200));
    let sent: Vec<String> = l.t3.sent.lock().unwrap().iter().map(|(_, m)| m.clone()).collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let at: Vec<usize> = ["first words", "second words", "fourth words", "a task finished"].iter().map(|w| sent[0].find(w).unwrap_or_else(|| panic!("{w}: {}", sent[0]))).collect();
    assert!(at.windows(2).all(|w| w[0] < w[1]), "in order: {}", sent[0]);
    assert_eq!(sent[0].matches("while you were down; nobody has answered it yet").count(), 4, "{}", sent[0]);
    assert!(sent[0].contains("a task finished at "), "{}", sent[0]);
    // Answered input is never replayed.
    tell(&l, Some(down(9, MAIN, "quota", "r-z")));
    open_card(&l);
    tell(&l, None);
    l.until("over", |l| l.em.outage().is_none());
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(l.t3.sent.lock().unwrap().len(), 1);
    let _ = l.stop.send(true);
}

/// A continued run takes over two inputs and fails too: both are unanswered again, in order.
#[test]
fn inputs_a_continued_run_took_over_are_not_lost_when_it_fails_too() {
    let l = lab(TWO);
    let r = |id: &str| Relayed { id: id.into(), kind: "typed".into(), text: id.into(), images: vec![] };
    l.em.open.lock().unwrap().push(r("b"));
    l.em.open_runs.lock().unwrap().insert("b".into(), Some("r2".into()));
    l.em.carried.lock().unwrap().insert("b".into(), vec![r("a")]);
    l.em.strand("b");
    l.em.strand("b");
    assert_eq!(l.em.unanswered().iter().map(|(r, run)| (r.id.as_str(), run.as_deref())).collect::<Vec<_>>(), [("a", Some("r2")), ("b", Some("r2"))]);
    let _ = l.stop.send(true);
}

fn notices(l: &Lab) -> Vec<String> {
    l.side.cues.lock().unwrap().iter().filter_map(|c| match c { ui::HealthCue::Notice { label, .. } => Some(label.clone()), _ => None }).collect()
}
/// He chose to wait: nothing moves by itself, and the account is taken up when its check passes.
/// ---- fix1203 ux ---- (bug note 2026-12-03T18-42-23) On 3 Dec his next words wiped the wait: the card, its
/// countdown and its 27-word line came back each time he spoke, and the countdown's notice still opened 3.1 s after
/// he picked Wait. Now Wait withdraws that notice and holds: his words get only the quiet waiting line.
#[test]
fn waiting_moves_nothing_until_the_account_works_and_his_words_keep_it() {
    let l = lab(TWO);
    spend(&l, &[MAIN, "antigravity"], agent::now_ms() + 3_600_000);
    l.t3.check_fails.lock().unwrap().insert(TWO.into(), EXPIRED.into());
    tell(&l, Some(down(1, TWO, "failing", "r1")));
    l.pick(rec::PREFIX, "Wait for");
    l.until("the card is gone", |l| l.card(rec::PREFIX).is_none());
    assert!(l.side.cues.lock().unwrap().iter().any(|c| matches!(c, ui::HealthCue::Clear { key } if key == ui::island::AGENT_NOTICES)), "Wait withdraws the countdown's notice");
    std::thread::sleep(Duration::from_millis(rec::COUNTDOWN_MS + 300));
    assert!(moves(&l).is_empty() && l.card(rec::PREFIX).is_none());
    let (spoken, shown) = (l.side.said.lock().unwrap().len(), notices(&l).len());
    for (n, words) in ["are you there?", "hello?", "still waiting"].iter().enumerate() {
        input(&l, &format!("w{n}"), "typed", words);
        std::thread::sleep(Duration::from_millis(250));
    }
    std::thread::sleep(Duration::from_millis(rec::COUNTDOWN_MS + 300));
    assert!(l.card(rec::PREFIX).is_none(), "his words never bring the card back");
    assert!(moves(&l).is_empty(), "nor a countdown that moves it");
    assert_eq!(l.side.said.lock().unwrap().len(), spoken, "nothing said again: {}", said(&l.side));
    assert_eq!(notices(&l).len(), shown, "no island notice: {:?}", &notices(&l)[shown..]);
    assert!(l.em.outage().unwrap().waiting, "the wait holds");
    let waiting = format!("{}waiting", crate::emergency_local::CARD_PREFIX);
    assert!(l.side.notices.lock().unwrap().iter().rev().find(|n| n.id == waiting).is_some_and(|n| format!("{n:?}").contains("your words are kept")));
    l.t3.check_fails.lock().unwrap().clear();
    l.until("taken up again", |l| moves(l) == [TWO]);
    let _ = l.stop.send(true);
}

/// ---- fix1203 ux ---- (bug note 2026-12-03T18-42-23) While he waits, naming what works still moves there.
#[test]
fn while_waiting_a_spoken_name_still_picks() {
    let l = lab(TWO);
    spend(&l, &[MAIN, "antigravity"], agent::now_ms() + 3_600_000);
    tell(&l, Some(down(1, TWO, "failing", "r1")));
    l.pick(rec::PREFIX, "Wait for");
    l.until("the card is gone", |l| l.card(rec::PREFIX).is_none());
    input(&l, "w", "typed", "switch to Grok");
    l.until("it goes to Grok", |l| moves(l) == ["grok"]);
    let _ = l.stop.send(true);
}

/// ---- fix1203 ux ---- (bug note 2026-12-03T18-42-24) On 3 Dec, 3 s after "Now on Claude · Sonnet 5.5", his words
/// put "The agent is down · your words are kept" on the island while the move was still on its way. A move in flight
/// says it is switching; only its failure brings the card back.
#[test]
fn words_during_a_move_say_it_switches_never_that_the_agent_is_down() {
    let l = lab(TWO);
    tell(&l, Some(down(1, TWO, "quota", "r1")));
    open_card(&l);
    l.pick(rec::PREFIX, "Claude ·");
    l.until("the move is asked for", |l| moves(l) == [MAIN]);
    let shown = notices(&l).len();
    input(&l, "w", "typed", "are you there?");
    l.until("a notice", |l| notices(l).len() > shown);
    std::thread::sleep(Duration::from_millis(100));
    let new = notices(&l)[shown..].to_vec();
    assert!(new.iter().all(|n| !n.contains("The agent is down")), "{new:?}");
    assert!(new.iter().any(|n| n.starts_with("Switching to Claude")), "{new:?}");
    assert!(l.card(rec::PREFIX).is_none(), "no card while the move is checked");
    let _ = l.stop.send(true);
}

#[test]
fn a_warning_is_spoken_once_ever_and_stays_on_the_island() {
    let l = lab(TWO);
    for _ in 0..3 { l.em.warn("end:x:1".into(), "Claude code 2's subscription ends at 02:00.".into()); }
    l.until("said", |l| said(&l.side).contains("subscription ends"));
    l.until("kept", |l| l.em.state.lock().unwrap().warned == ["end:x:1"]);
    assert_eq!(l.side.said.lock().unwrap().iter().filter(|s| s.contains("subscription ends")).count(), 1);
    assert_eq!(l.side.notices.lock().unwrap().iter().filter(|n| n.id == "relay-warning:end:x:1" && n.expires_ms.is_none()).count(), 1);
    let _ = l.stop.send(true);
}

/// The lab command: one line per instance, names and results only, every thread archived.
#[test]
fn the_lab_command_reports_each_instance_and_leaves_no_thread() {
    let l = lab(TWO);
    l.t3.check_fails.lock().unwrap().insert(MAIN.into(), "You've hit your weekly limit for someone@example.com".into());
    l.t3.check_hangs.lock().unwrap().push("grok".into());
    l.t3.launch_errs.lock().unwrap().push("antigravity".into());
    let out = l.rt.block_on(choices_report(l.t3.clone(), None, CHECK_LIMIT)).unwrap();
    let (results, threads) = out.split_once("\n\nCheck threads:\n").unwrap();
    let sorted = |t: &str| { let mut v: Vec<String> = t.lines().map(str::to_owned).collect(); v.sort(); v };
    assert_eq!(sorted(results), ["antigravity failed: did not answer", "claudeAgent failed: out of quota", "claudeAgent_claude_code_2 failed: sign-in failed", "codex passed", "grok failed: did not answer"]);
    assert_eq!(sorted(threads), ["antigravity", MAIN, TWO, "codex", "grok"].map(|i| format!("{i} archived")), "also after a timeout and a launch that erred");
    // T3's narrowest mode each instance offers.
    let modes: std::collections::HashMap<String, String> = l.t3.checks.lock().unwrap().iter().map(|(t, _, m)| (t.clone(), m.clone())).collect();
    assert_eq!((modes["check-codex"].as_str(), modes["check-grok"].as_str()), ("approval-required", "full-access"), "grok offers nothing narrower here");
    // An archive that keeps failing is reported, and the next sweep takes the thread.
    l.t3.launch_errs.lock().unwrap().clear();
    l.t3.check_hangs.lock().unwrap().clear();
    l.t3.archive_fails.store(15, Ordering::SeqCst);
    let out = l.rt.block_on(choices_report(l.t3.clone(), None, CHECK_LIMIT)).unwrap();
    assert_eq!(out.matches("NOT archived").count(), 5, "{out}");
    std::thread::sleep(Duration::from_millis(STRAY_MS + 50));
    assert!(l.rt.block_on(sweep(&*l.t3)));
    assert!(l.rt.block_on(l.t3.check_threads(ACCOUNT_CHECK_TITLE)).unwrap().is_empty());
    // A subscription past its end: last, whatever its place.
    let listed: Arc<Mutex<Vec<Check>>> = Default::default();
    let into = listed.clone();
    let found = Arc::new(move |f| if let Found::Listed(s) = f { *into.lock().unwrap() = s.checks });
    let ended = BTreeMap::from([(MAIN.to_owned(), 1)]);
    l.rt.block_on(scan(l.t3.clone(), None, routing::Failed::default(), em::default_order(), BTreeMap::new(), ended, CHECK_LIMIT, found));
    assert_eq!(listed.lock().unwrap().last().unwrap().route.instance, MAIN);
    let _ = l.stop.send(true);
}

/// The account it moved to fails within minutes: a new scan finds the one that failed first working again. He may pick
/// it; the countdown never goes back there within half an hour (review 29 Nov, 5).
#[test]
fn a_second_outage_offers_the_first_account_and_never_goes_back_by_itself() {
    let l = lab(TWO);
    for i in [MAIN, "grok", "antigravity"] { l.t3.check_fails.lock().unwrap().insert(i.into(), "run failed".into()); }
    tell(&l, Some(down(1, TWO, "sign_in", "r1")));
    assert!(open_card(&l)[0].starts_with("Codex"));
    assert!(l.em.spoken("Codex"));
    l.until("the move is asked for", |l| moves(l) == ["codex"]);
    hopped(&l, "codex");
    l.until("over", |l| l.em.outage().is_none());
    l.t3.check_fails.lock().unwrap().remove(TWO);
    tell(&l, Some(down(2, "codex", "quota", "r2")));
    let card = open_card(&l);
    assert!(card[0].starts_with("Claude code 2"), "{card:?}");
    assert!(said(&l.side).contains("Pick where I go on the card.") && !said(&l.side).contains("Nothing else works"));
    let lines = l.side.said.lock().unwrap().len();
    let scans = checks(&l).len();
    l.until("it scans on by itself", |l| checks(l).len() >= scans + 4);
    std::thread::sleep(Duration::from_millis(rec::COUNTDOWN_MS));
    assert_eq!(moves(&l), ["codex"], "no ping-pong");
    assert_eq!(l.side.said.lock().unwrap().len(), lines, "the same choices are not said again");
    assert!(l.em.spoken("Claude code 2"));
    l.until("his own pick goes there", |l| moves(l) == ["codex", TWO]);
    let _ = l.stop.send(true);
}

/// Review 29 Nov, 1: a passing error. The account answers its check, so the relay goes on there: no card, nothing said,
/// what was held goes in. Twice in half an hour; then it is an outage. night1130 relay-switch: a dead sign-in is no
/// passing error (no check of it, no resume), so this is a failure of no certain kind.
#[test]
fn a_passing_error_resumes_in_place_in_silence_at_most_twice() {
    let l = lab(TWO);
    l.t3.check_fails.lock().unwrap().clear();
    for n in 1..=2u64 {
        tell(&l, Some(down(n, TWO, "failing", "r1")));
        l.until("resumed where it is", |l| moves(l).len() == n as usize);
        assert_eq!(moves(&l).last().map(String::as_str), Some(TWO));
        input(&l, &format!("w{n}"), "typed", &format!("words {n}"));
        l.until("held meanwhile", |l| l.em.arrived.lock().unwrap().contains_key(&format!("w{n}")));
        tell(&l, None);
        l.until("what was held goes in", |l| l.t3.sent.lock().unwrap().iter().any(|(_, m)| m.contains(&format!("words {n}"))));
    }
    assert!(l.side.said.lock().unwrap().is_empty() && !l.side.notices.lock().unwrap().iter().any(|n| n.id.starts_with(rec::PREFIX)), "{}", said(&l.side));
    tell(&l, Some(down(3, TWO, "failing", "r1")));
    let card = open_card(&l);
    assert!(card.iter().any(|c| c.starts_with("Codex")), "{card:?}");
    l.until("the countdown goes elsewhere", |l| moves(l).len() == 3);
    assert_ne!(moves(&l)[2], TWO);
    let _ = l.stop.send(true);
}

/// Review 29 Nov, 2: a move held by live work says why on a card. His own goes back to the choices after its limit, or
/// is forced by his click; the countdown's never is, and ends on a standing card.
#[test]
fn a_held_move_says_why_is_bounded_and_is_forced_only_by_him() {
    let held = |work: Option<&str>| { let mut d = down(1, TWO, "quota", "r1"); d.busy = true; d.blocked = work.map(str::to_owned); d };
    let l = lab(TWO);
    tell(&l, Some(down(1, TWO, "quota", "r1")));
    open_card(&l);
    // In place (the same app): a move to another app opens a new thread and holds nothing.
    l.pick(rec::PREFIX, "Claude ·");
    l.until("the move is asked for", |l| moves(l) == [MAIN]);
    tell(&l, Some(held(Some("a sub-agent"))));
    l.until("the card says why", |l| l.card(rec::PREFIX).is_some_and(|(_, c)| c == [FORCE, OTHERS]));
    assert!(said(&l.side).contains("The switch to Claude waits for a sub-agent."));
    // Its limit: the choices again, with no word from the engine.
    l.until("back to the choices", |l| l.card(rec::PREFIX).is_some_and(|(_, c)| c.iter().any(|x| x.starts_with("Grok"))));
    assert_eq!((*l.side.drops.lock().unwrap(), *l.side.forced.lock().unwrap()), (1, 0));
    l.pick(rec::PREFIX, "Claude ·");
    l.until("asked again", |l| moves(l).len() == 2);
    tell(&l, Some(held(Some("a sub-agent"))));
    l.until("the card says why", |l| l.card(rec::PREFIX).is_some_and(|(_, c)| c == [FORCE, OTHERS]));
    assert!(!l.em.spoken("just move it anyway then"));
    l.pick(rec::PREFIX, FORCE);
    l.until("forced", |l| *l.side.forced.lock().unwrap() == 1);
    tell(&l, Some(held(Some("a sub-agent"))));
    std::thread::sleep(Duration::from_millis(50));
    assert!(l.card(rec::PREFIX).is_none(), "the engine's older word does not bring the card back");
    let _ = l.stop.send(true);

    let l = lab(TWO);
    for i in ["codex", "grok", "antigravity"] { l.t3.check_fails.lock().unwrap().insert(i.into(), "run failed".into()); }
    tell(&l, Some(down(1, TWO, "quota", "r1")));
    open_card(&l);
    l.until("the countdown moves it", |l| moves(l) == [MAIN]);
    tell(&l, Some(held(Some("a background command"))));
    l.until("said", |l| said(&l.side).contains("waits for a background command. I switch when it ends"));
    let cues = l.side.cues.lock().unwrap().len();
    input(&l, "w", "typed", "are you there?");
    l.until("his words are answered by a cue, whatever waits", |l| l.side.cues.lock().unwrap().len() > cues);
    l.until("its limit", |l| said(&l.side).contains("a background command is still running. Pick on the card."));
    open_card(&l);
    std::thread::sleep(Duration::from_millis(rec::COUNTDOWN_MS + 200));
    assert_eq!((moves(&l).len(), *l.side.forced.lock().unwrap()), (1, 0), "nothing more by itself, and nothing was ended");
    let _ = l.stop.send(true);
}

/// Review 29 Nov, 9: the controller's end cancels a sign-in at once.
#[test]
fn stopping_ends_a_running_sign_in() {
    let l = lab(TWO);
    tell(&l, Some(down(1, TWO, "sign_in", "r1")));
    l.pick(rec::PREFIX, "Sign in again");
    l.until("it runs", |l| l.side.logins.asked.lock().unwrap().len() == 1);
    let _ = l.stop.send(true);
    l.until("cancelled", |l| *l.side.logins.cancelled.lock().unwrap() == 1);
}

/// Review 29 Nov, 11: a countdown that ran out while Heimdall was down moves nothing; a new scan decides.
#[test]
fn an_expired_countdown_of_an_earlier_run_needs_a_new_scan() {
    let l = lab(TWO);
    tell(&l, Some(down(1, TWO, "quota", "r1")));
    open_card(&l);
    let mut v = serde_json::to_value(l.em.state.lock().unwrap().clone()).unwrap();
    let _ = l.stop.send(true);
    v["outage"]["card"]["until_ms"] = json!(1);
    let old = v["outage"]["card"]["request_id"].as_str().unwrap().to_owned();
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("data").join(em::DIR);
    std::fs::create_dir_all(&to).unwrap();
    std::fs::write(to.join("state.json"), v.to_string()).unwrap();
    let l = Lab::at(dir, &[]);
    l.em.resume();
    l.until("the old card is put away", |l| l.em.outage().is_some_and(|o| o.card.is_none()));
    l.em.answer(&old, "Codex · codex-a");
    std::thread::sleep(Duration::from_millis(200));
    assert!(moves(&l).is_empty() && checks(&l).is_empty());
    l.t3.check_fails.lock().unwrap().insert("codex".into(), "run failed".into());
    tell(&l, Some(down(1, TWO, "quota", "r1")));
    l.until("the new scan's choice is taken", |l| moves(l).len() == 1);
    assert_ne!(moves(&l)[0], "codex", "it no longer works");
    let _ = l.stop.send(true);
}

/// Review 29 Nov, 12: a slow list does not shorten the checks; he hears within seconds that it looks; the card shows
/// what has passed, later passes join it unsaid, its countdown unchanged; nothing is called broken before every check
/// has ended.
#[test]
fn slow_starts_are_waited_for_and_never_in_silence() {
    let l = lab(TWO);
    l.t3.slow_catalog_ms.store(400, Ordering::SeqCst);
    *l.t3.check_hangs.lock().unwrap() = vec![MAIN.into(), "grok".into(), "antigravity".into(), "codex".into()];
    tell(&l, Some(down(1, TWO, "sign_in", "r1")));
    l.until("said within seconds", |l| said(&l.side).contains("Claude code 2 can't answer: sign-in failed. I'm checking what else works."));
    l.until("still checking", |l| l.side.notices.lock().unwrap().iter().any(|n| n.text.starts_with("Still checking")));
    assert!(!said(&l.side).contains("Nothing else works") && moves(&l).is_empty());
    l.t3.check_hangs.lock().unwrap().retain(|i| i != "codex");
    l.until("the first pass starts the countdown", |l| l.card(rec::PREFIX).is_some_and(|(_, c)| c[0].starts_with("Codex")));
    let (id, until, lines) = (l.card(rec::PREFIX).unwrap().0, l.em.outage().unwrap().card.unwrap().until_ms, l.side.said.lock().unwrap().len());
    l.t3.check_hangs.lock().unwrap().retain(|i| i != "grok");
    l.until("a later pass joins the same card", |l| l.card(rec::PREFIX).is_some_and(|(i, c)| i == id && c.iter().any(|x| x.starts_with("Grok"))));
    assert_eq!((l.em.outage().unwrap().card.unwrap().until_ms, l.side.said.lock().unwrap().len()), (until, lines));
    l.until("it goes where it said", |l| moves(l) == ["codex"]);
    let _ = l.stop.send(true);

    let l = lab(TWO);
    *l.t3.check_hangs.lock().unwrap() = vec![MAIN.into(), "grok".into(), "antigravity".into(), "codex".into()];
    let began = std::time::Instant::now();
    tell(&l, Some(down(1, TWO, "sign_in", "r1")));
    l.until("nothing works", |l| said(&l.side).contains("Nothing else works"));
    assert!(began.elapsed() >= CHECK_LIMIT, "only once every check had its time");
    let _ = l.stop.send(true);
}

#[test]
fn ultra_outage_never_probes_another_subscription() {
    let l = Lab::new(&[]);
    let ultra = "opencode_ultra";
    l.t3.extra.lock().unwrap().push(account(ultra, "Ultra", "opencode", "google-ai-plan/gemini-4-neon"));
    let failed = routing::Failed { instance: Some(ultra.into()), driver: Some("opencode".into()), ..Default::default() };
    let ends = l.rt.block_on(scan(l.t3.clone(), Some(ultra), failed, em::default_order(), BTreeMap::new(),
        BTreeMap::new(), CHECK_LIMIT, Arc::new(|f| if let Found::Listed(s) = f {
            assert!(s.reached && s.checks.is_empty());
        })));
    assert!(ends.is_empty() && checks(&l).is_empty());
    let _ = l.stop.send(true);
}

#[test]
fn glimmer_2057_muse_outage_never_checks_a_cloud_substitute() {
    let l = Lab::new(&[]);
    let model = "meta-models/Muse-Glimmer-1.5-30B-GGUF:INT4-Q4_K";
    let mut entry = account("muse", "Muse", "muse", model);
    entry["runtimeModes"] = json!(["full-access"]);
    entry["canRunChildTask"] = json!(true);
    l.t3.extra.lock().unwrap().push(entry);
    for unavailable in [true, false] {
        let failed = routing::Failed { instance: unavailable.then(|| "muse".into()), driver: Some("muse".into()),
            model: Some(model.into()), ..Default::default() };
        let ends = l.rt.block_on(scan(l.t3.clone(), Some("muse"), failed, em::default_order(), BTreeMap::new(),
            BTreeMap::new(), CHECK_LIMIT, Arc::new(move |f| if let Found::Listed(s) = f {
                assert!(s.reached);
                assert_eq!(s.checks.len(), usize::from(!unavailable));
                assert!(s.checks.iter().all(|c| c.route.instance == "muse" && c.route.model == model));
            })));
        for (_, end) in ends { let _ = l.rt.block_on(end).unwrap(); }
    }
    assert_eq!(checks(&l), ["muse"]);
    let _ = l.stop.send(true);
}

/// Bug note 2026-12-26T18-15-30: when the harness-owned relay fails with `Provider session failed to open`, Heimdall
/// immediately notifies the user by voice + island notice + pull-down warning, rate-limits consecutive failures, and
/// clears the streak once a turn succeeds.
#[test]
fn provider_session_open_failure_notifies_once_and_clears_on_recovery() {
    let l = Lab::new(&[]);
    l.em.test_owned.store(true, Ordering::Release);
    *l.t3.extra.lock().unwrap() = vec![account("antigravity", "Antigravity", "antigravity", "gemini-4-neon")];
    l.em.configure(Options { order: em::default_order(), skip_relay: false, relay_model: None, relay_account: Some("antigravity".into()) });
    l.em.choose(true);
    l.until("the relay acts on antigravity", |l| {
        if l.em.state.lock().unwrap().trying.is_some() { let _ = l.call("islands_list", json!({})); }
        l.em.phase() == Phase::Covering
    });
    let err = "run failed: Provider session failed to open: Failed to open antigravity provider session provider-session:provider-instance:antigravity:thread:mcp%3Aexample:fixture";
    *l.t3.fail_text.lock().unwrap() = Some(err.into());
    l.t3.failing.lock().unwrap().push("antigravity".into());

    input(&l, "u1", "wake", "hello");
    l.until("spoken failure notification fires", |l| !l.side.said.lock().unwrap().is_empty());
    let spoken = said(&l.side);
    assert!(spoken.contains("Antigravity") && spoken.contains("T3 Code"), "unexpected spoken line: {spoken}");
    assert!(
        l.side.cues.lock().unwrap().iter().any(|c| matches!(c, ui::HealthCue::Notice { part: ui::Part::Agent, label } if label.contains("session failed"))),
        "expected island HealthCue::Notice for session open failure"
    );
    assert!(
        l.side.notices.lock().unwrap().iter().any(|n| n.id == super::RELAY_FAIL_NOTICE_ID),
        "expected pull-down AgentNotice with id {}",
        super::RELAY_FAIL_NOTICE_ID
    );

    // Consecutive failures within cooldown must not spam voice notifications.
    input(&l, "u2", "wake", "are you there");
    l.until("second consecutive failure counted", |l| l.em.relay_fail_streak.load(Ordering::Acquire) >= 2);
    assert_eq!(l.side.said.lock().unwrap().len(), 1, "should rate-limit repeated session-open failure notifications");

    // A subsequent successful turn clears the failure streak and cooldown.
    l.t3.failing.lock().unwrap().clear();
    l.t3.complete.store(true, Ordering::Release);
    input(&l, "u4", "wake", "working now");
    l.until("streak cleared on successful turn", |l| l.em.relay_fail_streak.load(Ordering::Acquire) == 0);
    assert_eq!(l.em.last_fail_notify_ms.load(Ordering::Acquire), 0);
    let _ = l.stop.send(true);
}
