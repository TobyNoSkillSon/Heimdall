//! Emergency mode (docs/emergency.md; ~00:05): while Heimdall's agent is down, everything that would
//! have woken it goes into its conversation as context and to the cover agent, and starts no turn of its own.
use super::*;
use crate::emergency::{Relay, Relayed, HELD};

const QUOTA: &str = "The ChatGPT user has reached their Subscription Sharing usage limit. Ask the user to try again after their usage limit resets or use an API key instead.";

fn relay() -> (Relay, Arc<Mutex<Vec<Relayed>>>) {
    let got = Arc::new(Mutex::new(Vec::new()));
    let sink = got.clone();
    (Arc::new(move |r: Relayed| sink.lock().unwrap().push(r)), got)
}
fn prompts(sim: &Sim) -> usize {
    sim.inputs().iter().filter(|i| i.kind == InputKind::Prompt).count()
}

/// E1: the 26 Oct 23:33 outage replayed. A wake fails on the quota; emergency mode holds turns. Toby's words, the
/// failed wake's words, a typed message and a task's result each reach the conversation once as held context and the
/// cover agent once, and none starts a turn. Off again, his next words get a turn of their own and nothing held is
/// sent twice.
#[test]
fn e1_held_input_is_context_for_the_agent_and_a_message_for_the_cover_agent_never_a_turn() {
    let mut sim = Sim::new(EVENING_MS);
    sim.advance(MIN);
    // A spent quota is never resent (notice::quota_exhausted): one failed request.
    sim.world.lock().unwrap().replies.push_back(vec![Step::Think(500), Step::Fail(QUOTA.into())]);
    sim.say("Heimdall, what's on the plan tonight?");
    sim.settle();
    let turns = prompts(&sim);
    let (relay, got) = relay();
    sim.rt.block_on(sim.bridge.hold_turns(Some(relay))).unwrap();
    sim.pump();
    assert!(sim.bridge.holding_turns());
    // The words the failed request left unanswered went to the cover agent at once.
    {
        let got = got.lock().unwrap();
        assert_eq!(got.len(), 1, "{got:#?}");
        assert_eq!(got[0].kind, "wake");
        assert!(got[0].text.contains("what's on the plan tonight?"), "{}", got[0].text);
    }
    sim.advance(20 * S);
    sim.say("Are you there?");
    sim.typed("Typed while he was down");
    assert!(sim.t3(T3Event::Finished { thread: "t1".into(), run: "r1".into(), owned: true, text: "Tests pass.".into() }));
    sim.settle();
    sim.advance(2 * MIN);
    sim.settle();
    assert_eq!(prompts(&sim), turns, "no turn while held: {:#?}", sim.inputs());
    let got = got.lock().unwrap().clone();
    let kinds: Vec<&str> = got.iter().map(|r| r.kind.as_str()).collect();
    assert_eq!(kinds, ["wake", "wake", "typed", "result"], "{got:#?}");
    assert!(got[1].text.contains("Are you there?") && !got[1].text.contains("what's on the plan"), "each line once: {}", got[1].text);
    assert!(got[3].text.contains("Tests pass."));
    // Every one of them is in the conversation, marked, in order.
    let held: Vec<String> = sim.appends().into_iter().filter(|a| a.text.starts_with(HELD)).map(|a| a.text).collect();
    assert_eq!(held.len(), 4, "{held:#?}");
    assert!(held[1].contains("Are you there?") && held[2].contains("Typed while he was down") && held[3].contains("Tests pass."));
    // Back: his next words start a turn, carrying only themselves.
    sim.rt.block_on(sim.bridge.hold_turns(None)).unwrap();
    sim.advance(10 * S);
    sim.say("Are you back?");
    sim.settle();
    let wakes = sim.wakes();
    let last = wakes.last().unwrap();
    assert!(last.text.contains("Are you back?") && !last.text.contains("Are you there?") && !last.text.contains("what's on the plan"), "{}", last.text);
    assert_eq!(prompts(&sim), turns + 1);
    assert_eq!(got.len(), 4, "nothing relayed after the hold ends");
    sim.check_global();
}

/// E2: a held input is context even while the provider side blocks turns, and work waiting for an answer is what the
/// no-answer check counts: a queued wake is, a question waiting for Toby is not.
#[test]
fn e2_waiting_for_an_answer_counts_toby_s_words_not_notices() {
    let mut sim = Sim::new(EVENING_MS);
    sim.advance(MIN);
    sim.settle();
    assert!(!sim.bridge.awaiting_answer());
    sim.world.lock().unwrap().replies.push_back(vec![Step::Think(60 * S), Step::Final("ok")]);
    sim.say("Long one");
    assert!(sim.bridge.awaiting_answer(), "a running turn waits for its answer");
    sim.settle();
    assert!(!sim.bridge.awaiting_answer());
    let (relay, got) = relay();
    sim.rt.block_on(sim.bridge.hold_turns(Some(relay))).unwrap();
    sim.bridge.status = crate::Status::AuthBlocked("ChatGPT: sign in again".into());
    sim.say("Still there?");
    sim.settle();
    assert_eq!(got.lock().unwrap().len(), 1);
    assert!(sim.appends().iter().any(|a| a.text.starts_with(HELD) && a.text.contains("Still there?")), "appended while turns are blocked");
    assert!(!sim.bridge.awaiting_answer(), "held words wait for nobody");
}

/// E3 (review 27 Oct): a wake in flight when the hold begins (the agent hangs, then its request fails and is queued for
/// a resend) is held when it comes back: no turn while the agent is down, and the cover agent gets its words.
#[test]
fn e3_a_wake_in_flight_when_the_hold_begins_is_held_when_it_fails() {
    let mut sim = Sim::new(EVENING_MS);
    sim.advance(MIN);
    sim.settle();
    sim.world.lock().unwrap().replies.push_back(vec![Step::Think(30 * S), Step::Fail("503 Service Unavailable".into())]);
    sim.say("Check the build, please");
    sim.advance(S);
    let turns = prompts(&sim);
    let (relay, got) = relay();
    sim.rt.block_on(sim.bridge.hold_turns(Some(relay))).unwrap();
    assert!(got.lock().unwrap().is_empty(), "its words belong to the running request");
    sim.settle();
    sim.advance(2 * MIN);
    sim.settle();
    assert_eq!(prompts(&sim), turns, "no resend while held: {:#?}", sim.inputs());
    let got = got.lock().unwrap().clone();
    assert_eq!(got.len(), 1, "{got:#?}");
    assert!(got[0].kind == "wake" && got[0].text.contains("Check the build, please"), "{got:#?}");
}

/// E4 (review 27 Oct): a hand-back's "while you were down" left queued when the hold comes back is Heimdall's own and
/// never reaches the cover agent; input that arrived as emergency mode ended (`emergency-late-`) wakes the agent even
/// while held.
#[test]
fn e4_a_stale_hand_back_is_dropped_and_late_input_still_wakes() {
    let mut sim = Sim::new(EVENING_MS);
    sim.advance(MIN);
    sim.settle();
    sim.world.lock().unwrap().replies.push_back(vec![Step::Think(20 * S), Step::Final("ok")]);
    sim.say("Busy turn");
    sim.advance(S);
    sim.rt.block_on(sim.bridge.notice("emergency-back-1", "while you were down", "While you were down: …", crate::notice::NoticeKind::Scheduled, None)).unwrap();
    let (relay, got) = relay();
    sim.rt.block_on(sim.bridge.hold_turns(Some(relay))).unwrap();
    sim.settle();
    assert!(got.lock().unwrap().iter().all(|r| !r.text.contains("While you were down")), "{:#?}", got.lock().unwrap());
    assert!(sim.inputs().iter().all(|i| !i.text.contains("While you were down")));
    let turns = prompts(&sim);
    sim.advance(MIN);
    assert!(sim.notice("emergency-late-w9", "[Arrived while emergency mode was ending; nobody answered it] Toby said: hello?"));
    sim.settle();
    assert_eq!(prompts(&sim), turns + 1, "late input wakes the agent");
    assert!(got.lock().unwrap().iter().all(|r| !r.text.contains("hello?")));
}

/// Toby, 20:44: in relay mode Pi's session mirrors the relay thread for as long as it acts, so a long relay grows it.
/// It is compacted as usual, never cut: idle compaction runs under a relay-mode hold, and still waits in emergency mode
/// (its provider is down).
#[test]
fn e5_a_long_relay_mirror_is_compacted_in_relay_mode_and_waits_in_emergency_mode() {
    for relay_mode in [false, true] {
        let mut sim = Sim::new(EVENING_MS);
        sim.bridge.set_compaction_policy(Some(crate::maintenance::CompactionPolicy::for_limits(crate::provider::Limits::for_context(252_571, Some(128_000)), true)));
        sim.world.lock().unwrap().window = 1_000_000;
        let (relay, _) = relay();
        sim.rt.block_on(sim.bridge.hold_turns(Some(relay))).unwrap();
        sim.bridge.set_hold_compacts(relay_mode);
        sim.world.lock().unwrap().context_tokens = Some(220_000);
        sim.advance(MIN);
        sim.settle();
        let started = sim.world.lock().unwrap().compactions_started;
        assert_eq!(started, usize::from(relay_mode), "relay mode {relay_mode}");
        assert_eq!(prompts(&sim), 0, "and no turn either way");
    }
}

/// E6 (bug notes 2026-11-21T20-24-33/20-25-31): one relay message per envelope kind, from the bridge that builds the
/// relayed input to the envelope that builds the relay thread's message. No line that every message would repeat.
#[test]
fn e6_each_relay_envelope_kind_says_only_what_is_new() {
    let mut sim = Sim::new(EVENING_MS);
    sim.advance(MIN);
    sim.settle();
    let (relay, got) = relay();
    sim.rt.block_on(sim.bridge.hold_turns(Some(relay))).unwrap();
    sim.pump();
    let wake = |sim: &mut Sim, words: &str, instruction: &str| {
        let o = sim.observation("Toby", words);
        let (id, at) = (o.id.clone(), o.timestamp_ms);
        sim.rt.block_on(sim.bridge.observe(o)).unwrap();
        sim.rt.block_on(sim.bridge.wake_keyed_through(None, instruction, &[], true, None, Some(&id), crate::Speaker::Toby)).unwrap();
        sim.pump();
        crate::notice::timed(&format!("[Mic · User] {words}"), at)
    };
    let standing = crate::relay_envelope::STANDING_WAKE;
    let voice = wake(&mut sim, "Why would we say this so many times?", standing);
    sim.advance(5 * S);
    let noted = wake(&mut sim, "Yeah.", &format!("{standing}\nYour question \"Install now?\" (ask-1) stays open."));
    sim.advance(5 * S);
    let unusual = wake(&mut sim, "Are you there?", "Heard and never answered by Heimdall's failing agent (each line names its speaker):");
    sim.typed("schedule website work tomorrow");
    for (id, text) in [
        ("terminal:mcp:w:run:1:completed", "Task 'Report' (mcp:w) completed. Final reply:\n\nnothing new"),
        ("ask-2", "Question ask-2: Toby clicked Install now. Question: Install now?"),
        ("selfwake:wake-a37a21", "Scheduled wake wake-a37a21: you set it at 23:35 yesterday for 02:05."),
        ("presence:ea22", "Phone bridge: Toby left home at 16:28."),
        ("t3-restarted:1795285532148", "Heimdall restarted. T3 work you still follow (its results still arrive as notices):\n- task mcp:e6f2 · 'Market research' · working"),
    ] {
        sim.advance(S);
        assert!(sim.notice(id, text), "{id}");
    }
    let sent: Vec<String> = got.lock().unwrap().iter().map(|r| crate::relay_envelope::text(&format!("[{}]", r.kind), &r.kind, &r.text)).collect();
    assert_eq!(
        sent,
        vec![
            voice,
            format!("{noted}\n\nYour question \"Install now?\" (ask-1) stays open."),
            format!("{unusual}\n\nUser's wake instruction:\nHeard and never answered by Heimdall's failing agent (each line names its speaker):"),
            "[typed] schedule website work tomorrow".to_owned(),
            "[result] Task 'Report' (mcp:w) completed. Final reply:\n\nnothing new".to_owned(),
            "[answer] Question ask-2: Toby clicked Install now. Question: Install now?".to_owned(),
            "[scheduled] Scheduled wake wake-a37a21: you set it at 23:35 yesterday for 02:05.".to_owned(),
            "[event] Phone bridge: Toby left home at 16:28.".to_owned(),
            "[event] Heimdall restarted. T3 work you still follow (its results still arrive as notices):\n- task mcp:e6f2 · 'Market research' · working".to_owned(),
        ]
    );
}

/// E7 (integrated review, 15 Dec): Pi coalesced a worker update and a task's result into the update's delivery (the
/// carrier, which took the result's kind), Pi could not take it, and then the relay took over. As one relay input it
/// was a "result" named by the update alone, so a reply about either settled the update's id as that result heard
/// (`t3::told`). Now each notice reaches the relay as itself: the update as an event under its own id, the result as
/// the result under its own, each with only its own words; nothing is left queued for Pi.
#[test]
fn e7_a_coalesced_delivery_reaches_the_relay_as_its_own_notices() {
    let mut sim = Sim::new(EVENING_MS);
    sim.say("start the night pass");
    sim.settle();
    sim.world.lock().unwrap().replies.push_back(vec![Step::Think(10 * S)]);
    sim.say("and check the build");
    let (update, result) = ("t3:mcp:w:r:done", "terminal:mcp:night:run-25:completed");
    assert!(sim.notice(update, "T3 update:\n- 'w' (yours) completed: the update"));
    assert!(sim.notice(result, "Task 'Night pass' (mcp:night) completed. Final reply:\n\nRebuilt, installed and verified."));
    sim.world.lock().unwrap().unavailable_prompts = u32::MAX;
    sim.advance(11 * S);
    sim.pump();
    // The update's delivery carries both, queued, as a result.
    let carrier: serde_json::Value = serde_json::from_str(&sim.bridge.db.query_row("SELECT wire FROM deliveries WHERE id=?1 AND state='queued'", [update], |r| r.get::<_, String>(0)).unwrap()).unwrap();
    assert_eq!(carrier["coalesced_notices"], serde_json::json!([update, result]), "{carrier:#}");
    assert_eq!(carrier["notice"], "result");
    sim.world.lock().unwrap().unavailable_prompts = 0;
    let (relay, got) = relay();
    sim.rt.block_on(sim.bridge.hold_turns(Some(relay))).unwrap();
    sim.pump();
    let got = got.lock().unwrap().clone();
    let notices: Vec<&Relayed> = got.iter().filter(|r| r.text.contains("[Heimdall notice: ")).collect();
    let ids: Vec<(&str, &str)> = notices.iter().map(|r| (r.id.as_str(), r.kind.as_str())).collect();
    let (update_held, result_held) = (format!("{update}:held"), format!("{result}:held"));
    assert_eq!(ids, [(update_held.as_str(), "event"), (result_held.as_str(), "result")], "{got:#?}");
    assert!(notices[0].text.contains("the update") && !notices[0].text.contains("Rebuilt"), "{}", notices[0].text);
    assert!(notices[1].text.starts_with(&format!("[Heimdall notice: {result}]")) && notices[1].text.contains("Rebuilt") && !notices[1].text.contains("the update"), "{}", notices[1].text);
    let left: i64 = sim.bridge.db.query_row("SELECT COUNT(*) FROM deliveries WHERE id IN (?1,?2) AND state IN ('queued','coalesced')", [update, result], |r| r.get(0)).unwrap();
    assert_eq!(left, 0, "both went to the relay, neither waits for Pi");
}
