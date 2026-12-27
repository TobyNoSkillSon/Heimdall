//! `harness` against a fake T3: every trouble kind, the switch order, one move per reset, the check that moves back
//! or on, a move that fails midway, the relay's binding, and a binding no other session can reuse.
use super::*;
use agent::accounts::{Kind, Window};
use std::sync::Mutex;

const NOW: u64 = 1_795_000_000_000;
const MIN: u64 = 60_000;
const MAIN: &str = "claudeAgent";
const TWO: &str = "claudeAgent_claude_code_2";

struct Fake {
    up: Mutex<bool>,
    refused: Mutex<Option<String>>,
    installed: bool,
    reopens: bool,
    view: Mutex<ThreadView>,
    providers: Vec<Provider>,
    calls: Mutex<Vec<String>>,
    sent: Mutex<Vec<String>>,
    /// Every clientRequestId T3 saw: a repeated one is T3's duplicate, never delivered (its idempotency).
    requests: Mutex<Vec<String>>,
    answered: Mutex<Option<(String, u64, Client)>>,
    work: Mutex<Option<String>>,
    /// Calls that fail once, in order of use: "configure", "configure-applied" (moved, but the call errs), "send", "bind".
    fail: Mutex<Vec<&'static str>>,
    data: tempfile::TempDir,
    /// Heimdall T3 is quiet (another Heimdall listens).
    quiet: Mutex<bool>,
    /// A crewmate's inbox still holds the step's message.
    held: Mutex<bool>,
    /// night1201 network: what the reachability watcher knows (`Port::network`).
    net: Mutex<agent::net::Seen>,
    /// fix1203 review: the Mac has no network path (`Port::mac_offline`), never the process-wide `agent::net::mac`.
    offline: Mutex<bool>,
}

fn provider(instance: &str, models: &[&str], enabled: bool) -> Provider {
    Provider { instance: instance.into(), enabled, models: models.iter().map(|m| m.to_string()).collect(), default_model: models.first().map(|m| m.to_string()), model_options: BTreeMap::new() }
}
fn all_providers() -> Vec<Provider> {
    vec![
        provider("codex", &["gpt-6.2-sol"], true),
        provider(MAIN, &["claude-opus-5-5", "claude-sonnet-5-5"], true),
        provider("cursor", &["composer"], false),
        provider("grok", &["grok-4.7-build"], true),
        provider(TWO, &["claude-opus-5-5"], true),
    ]
}
fn reading(instance: &str, resets_at_ms: u64) -> AccountQuota {
    AccountQuota { instance: instance.into(), kind: Kind::Claude, windows: vec![Window { name: "weekly".into(), used_percent: Some(100.0), resets_at_ms: Some(resets_at_ms) }], reached: None, error: None }
}
impl Fake {
    fn new(instance: &str) -> Fake {
        // night1201 network: each test's own allowed list and dead accounts. A failure the engine reads as a dead
        // account ("Your Claude subscription has ended.") marked it for the whole test process, so on 9a1fcca6 fifteen
        // tests that expect a move to the other Claude account failed whenever they ran after it.
        agent::accounts::isolate_this_thread();
        Fake {
            up: Mutex::new(true),
            refused: Mutex::new(None),
            installed: true,
            reopens: true,
            view: Mutex::new(ThreadView { instance: instance.into(), model: "claude-opus-5-5".into(), run: Some("r1".into()), state: "running".into(), error: None, options: None }),
            providers: all_providers(),
            calls: Mutex::new(vec![]),
            sent: Mutex::new(vec![]),
            requests: Mutex::new(vec![]),
            answered: Mutex::new(None),
            work: Mutex::new(None),
            fail: Mutex::new(vec![]),
            data: tempfile::tempdir().unwrap(),
            quiet: Mutex::new(false),
            held: Mutex::new(false),
            net: Mutex::new(agent::net::Seen::Up),
            offline: Mutex::new(false),
        }
    }
    fn fail(&self, run: &str, text: &str) {
        let mut v = self.view.lock().unwrap();
        v.run = Some(run.into());
        v.state = "failed".into();
        v.error = Some(text.into());
    }
    fn run(&self, run: &str, state: &str) {
        let mut v = self.view.lock().unwrap();
        v.run = Some(run.into());
        v.state = state.into();
        v.error = None;
    }
    fn instance(&self) -> String { self.view.lock().unwrap().instance.clone() }
    fn calls(&self) -> Vec<String> { self.calls.lock().unwrap().clone() }
    fn last_sent(&self) -> String { self.sent.lock().unwrap().last().cloned().unwrap_or_default() }
    fn answer(&self, thread: &str, at: u64, name: &str) { self.answer_from(thread, at, name, Some(at)); }
    fn answer_from(&self, thread: &str, at: u64, name: &str, session_ms: Option<u64>) {
        *self.answered.lock().unwrap() = Some((thread.into(), at, Client { name: name.into(), version: "1".into(), session_ms }));
    }
    fn fails(&self, call: &str) -> bool {
        let mut f = self.fail.lock().unwrap();
        match f.iter().position(|c| *c == call) { Some(i) => { f.remove(i); true } None => false }
    }
}
impl Port for Fake {
    async fn reach(&self) -> Reach {
        if let Some(why) = self.refused.lock().unwrap().clone() { return Reach::Refused(why); }
        if *self.up.lock().unwrap() { Reach::Up } else { Reach::Closed }
    }
    fn installed(&self) -> bool { self.installed }
    async fn reopen(&self) -> bool {
        self.calls.lock().unwrap().push("reopen".into());
        if self.reopens { *self.up.lock().unwrap() = true; }
        self.reopens
    }
    async fn thread(&self, _: &str) -> Result<ThreadView> { Ok(self.view.lock().unwrap().clone()) }
    async fn providers(&self) -> Result<Vec<Provider>> { Ok(self.providers.clone()) }
    async fn configure(&self, thread: &str, to: &Selection, options: Option<&Value>) -> Result<()> {
        if self.fails("configure") { anyhow::bail!("T3_UNAVAILABLE: transport failed"); }
        // T3's refusal at 08:07 on 24 Nov (bug note 2026-11-24T08-09-51).
        if self.fails("configure-busy") {
            anyhow::bail!(r#"T3_TOOL_FAILED: {{"_tag":"OrchestratorMcpFailure","code":"orchestration_error","message":"The current session is still running background agents or commands, and this change would end them. Wait for them to finish, or press Stop, then try again."}}"#);
        }
        self.calls.lock().unwrap().push(match options {
            Some(o) => format!("configure {thread} {} {} {o}", to.instance, to.model),
            None => format!("configure {thread} {} {}", to.instance, to.model),
        });
        let mut v = self.view.lock().unwrap();
        v.instance = to.instance.clone();
        v.model = to.model.clone();
        drop(v);
        if self.fails("configure-applied") { anyhow::bail!("T3_TIMEOUT: no answer within 15000 ms. A mutation may have been accepted"); }
        Ok(())
    }
    async fn send(&self, thread: &str, message: &str, request: &str) -> Result<Option<String>> {
        if self.fails("send") { anyhow::bail!("T3_UNAVAILABLE: transport failed"); }
        let mut seen = self.requests.lock().unwrap();
        if seen.iter().any(|r| r == request) {
            self.calls.lock().unwrap().push(format!("duplicate {thread}"));
            return Ok(None);
        }
        seen.push(request.into());
        self.calls.lock().unwrap().push(format!("send {thread}"));
        self.sent.lock().unwrap().push(message.into());
        Ok(Some(format!("sent-run-{}", seen.len())))
    }
    fn bind(&self, thread: &str, instance: &str, now_ms: u64) -> Result<String> {
        if self.fails("bind") { anyhow::bail!("the grant is for thread pending, not {thread}"); }
        self.calls.lock().unwrap().push(format!("bind {instance}"));
        Ok(heimdall_emergency::binding::issue(self.data.path(), thread, instance, now_ms)?)
    }
    fn unbind(&self) {
        self.calls.lock().unwrap().push("unbind".into());
        heimdall_emergency::binding::clear(self.data.path());
    }
    fn answered_binding(&self, thread: &str) -> bool { heimdall_emergency::binding::answered_binding(self.data.path(), thread) }
    fn binding(&self, thread: &str, now_ms: u64) -> Health { heimdall_emergency::binding::health(self.data.path(), thread, now_ms) }
    fn answered(&self, thread: &str, since_ms: u64) -> Option<Client> {
        self.answered.lock().unwrap().clone().filter(|(t, at, _)| t == thread && *at >= since_ms).map(|(_, _, c)| c)
    }
    async fn stop(&self, _: &str) -> Result<()> { self.calls.lock().unwrap().push("stop".into()); Ok(()) }
    async fn live_work(&self, _: &str) -> Option<String> { self.work.lock().unwrap().clone() }
    fn quiet(&self) -> bool { *self.quiet.lock().unwrap() }
    fn held(&self, _: &str) -> bool { *self.held.lock().unwrap() }
    fn network(&self, _: &str, _: u64, _: u64) -> agent::net::Seen { *self.net.lock().unwrap() }
    fn mac_offline(&self) -> bool { *self.offline.lock().unwrap() }
    async fn evacuate(&self, dead: &str, to: &str, _: &str, _: u64) -> Vec<String> {
        self.calls.lock().unwrap().push(format!("evacuate {dead} {to}"));
        vec!["crewmate Hub (t-hub)".into()]
    }
    fn asked_move_failed(&self, thread: &str, to: &str, why: &str) {
        self.calls.lock().unwrap().push(format!("asked_move_failed {thread} {to}: {why}"));
    }
}
fn harness(f: &Fake) -> Harness { Harness::open(f.data.path()) }
/// ---- fix1203 review ---- The relay's runs keep failing on `text` from `start` for `FAILING_LIMIT_MS`, one failed run
/// every four minutes as the backoff's retries would (each within `FAILING_GAP_MS` of the last), the last one `last`:
/// the last pass's outcome.
async fn keep_failing(f: &Fake, h: &mut Harness, thread: &str, text: &str, start: u64, last: &str) -> Vec<Outcome> {
    for i in 0..3 {
        f.fail(&format!("{last}-{i}"), text);
        assert_eq!(h.step(f, thread, Role::Relay, &[], start + i * 4 * MIN).await.unwrap(), [Outcome::Retried], "{i}");
    }
    f.fail(last, text);
    h.step(f, thread, Role::Relay, &[], start + FAILING_LIMIT_MS).await.unwrap()
}
fn rt() -> tokio::runtime::Runtime { tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap() }
fn token_in(message: &str) -> String {
    message.split_whitespace().find(|w| w.starts_with("hb-")).unwrap().trim_end_matches(['.', ',', ')']).to_owned()
}

#[test]
fn usage_limits_of_every_harness_and_their_resets_are_read() {
    assert_eq!(usage_limit("You've hit your weekly limit · resets Nov 9 at 1pm").as_deref(), Some("weekly"));
    assert_eq!(usage_limit("Usage limit reached\nThe provider says try again in 2 hours 13 minutes.").as_deref(), Some("usage"));
    assert_eq!(usage_limit("You've hit your usage limit. Upgrade to Pro or try again in 45 minutes.").as_deref(), Some("usage"));
    assert_eq!(usage_limit("stream error: usage_limit_reached (codexErrorInfo)").as_deref(), Some("usage"));
    assert_eq!(usage_limit("429 RESOURCE_EXHAUSTED: quota").as_deref(), Some("usage"));
    for no in ["API Error: 429 rate limit, retry in 20s", "Done: the usage limit check is fixed.", "Process exited with code 1"] {
        assert_eq!(usage_limit(no), None, "{no}");
    }
    assert_eq!(reset_after("try again in 2 hours 13 minutes.", NOW), Some((2 * 60 + 13) * MIN));
    assert_eq!(reset_after("the 7-day limit resets in 72h 52m.", NOW), Some((72 * 60 + 52) * MIN));
    assert_eq!(reset_after("try again in 3 days", NOW), Some(3 * 86_400_000));
    assert_eq!(reset_after("Claude AI usage limit reached|1795003600", NOW), Some(3_600_000));
    assert_eq!(reset_after("You've hit your weekly limit · resets Nov 9 at 1pm", NOW), None);
}

/// Review 20 Nov (neon 10): milliseconds epochs, resets already past, a later "in", and absurd numbers.
#[test]
fn resets_in_milliseconds_in_the_past_after_another_in_or_absurd_are_read_safely() {
    assert_eq!(reset_after("Claude AI usage limit reached|1795003600000", NOW), Some(3_600_000));
    assert_eq!(reset_after("Claude AI usage limit reached|1794999000", NOW), None, "a reset already past");
    assert_eq!(reset_after("Usage limit reached in Claude Pro. Retry in 2 hours.", NOW), Some(2 * 3_600_000));
    assert_eq!(reset_after("try again in 0 minutes", NOW), None);
    assert_eq!(reset_after("try again in 99999999999999999 days", NOW), Some(31 * 86_400_000));
    assert_eq!(reset_after("limit reached|99999999999999999999", NOW), None, "not a number that fits: no panic");
}

#[test]
fn the_order_is_the_other_claude_account_then_codex_then_grok_never_a_spent_or_disabled_one() {
    let p = all_providers();
    let none = BTreeMap::new();
    assert_eq!(targets(MAIN, &p, &[], &none, &none, NOW), [TWO, "codex", "grok"]);
    assert_eq!(targets(TWO, &p, &[], &none, &none, NOW), [MAIN, "codex", "grok"]);
    // Account 2 spent by the live reading; Codex seen spent by Heimdall: Grok.
    let reading = vec![reading(TWO, NOW + MIN)];
    let spent = BTreeMap::from([("codex".to_owned(), NOW + MIN)]);
    assert_eq!(targets(MAIN, &p, &reading, &spent, &none, NOW), ["grok"]);
    // A failed check keeps its target out until it ends.
    let failed = BTreeMap::from([("grok".to_owned(), NOW + MIN)]);
    assert!(targets(MAIN, &p, &reading, &spent, &failed, NOW).is_empty());
    assert_eq!(targets(MAIN, &p, &reading, &spent, &failed, NOW + MIN), [TWO, "codex", "grok"]);
    // The same model on another Claude account; a harness's default elsewhere.
    assert_eq!(target_model("claude-opus-5-5", &p[4]), "claude-opus-5-5");
    assert_eq!(target_model("claude-opus-5-5", &p[0]), "gpt-6.2-sol");
}

#[test]
fn a_usage_limit_moves_the_relay_to_the_other_claude_account_and_the_tool_call_confirms_it() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap().is_empty(), "a running thread is left alone");
        f.fail("r1", "You've hit your 5-hour limit · resets in 3h");
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        assert_eq!(out, [Outcome::Switched { from: Selection { instance: MAIN.into(), model: "claude-opus-5-5".into() }, to: Selection { instance: TWO.into(), model: "claude-opus-5-5".into() } }]);
        // night1126 crew-switchover: everyone else on the spent account is asked to follow.
        assert_eq!(f.calls(), ["unbind".to_owned(), format!("configure t-relay {TWO} claude-opus-5-5"), "send t-relay".into(), format!("evacuate {MAIN} {TWO}")]);
        let m = f.last_sent();
        assert!(m.contains("the main Claude account hit its 5-hour limit") && m.contains("islands_list") && !m.contains("bind_session"), "{m}");
        // No answer yet: waiting, nothing said.
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap().is_empty());
        // The agent's read-only call answered: checked, with the client that connected.
        f.answer("t-relay", NOW + 2 * MIN, "claude-code");
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + 2 * MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Verified { client: Some(c), .. }] if c.name == "claude-code"), "{out:?}");
        let records = h.journal.records();
        let switch = records.iter().find(|r| r["type"] == RECORD).unwrap();
        assert_eq!((switch["from"]["instance"].as_str(), switch["to"]["instance"].as_str(), switch["reset_ms"].as_u64()), (Some(MAIN), Some(TWO), Some(NOW + 3 * 3_600_000)));
        assert!(records.iter().any(|r| r["type"] == "harness check" && r["client"]["name"] == "claude-code"));
        // The same failed run is never handled twice.
        f.calls.lock().unwrap().clear();
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW + 3 * MIN).await.unwrap().is_empty());
        assert!(f.calls().is_empty());
    });
}

/// Review 20 Nov (neon 4, sol 3, opus N4): the check counts only the harness the thread moved to, and for another
/// Claude account only a proxy session that began after the move.
#[test]
fn the_check_ignores_a_late_call_from_the_old_session_or_another_harness() {
    rt().block_on(async {
        let mut f = Fake::new(MAIN);
        f.providers.retain(|p| p.instance != TWO);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your weekly limit · resets in 30h");
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        assert_eq!(f.instance(), "codex");
        // The old Claude session's in-flight call lands after the move: no check.
        f.answer("t-relay", NOW + MIN, "claude-code");
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap().is_empty());
        f.answer("t-relay", NOW + 2 * MIN, "codex-mcp-client");
        assert!(matches!(&h.step(&f, "t-relay", Role::Relay, &[], NOW + 2 * MIN).await.unwrap()[..], [Outcome::Verified { .. }]));
    });
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your 5-hour limit · resets in 3h");
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        // Same client name and version, from a proxy that began before the move: the old account's.
        f.answer_from("t-relay", NOW + MIN, "claude-code", Some(NOW - MIN));
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap().is_empty());
        f.answer_from("t-relay", NOW + 2 * MIN, "claude-code", Some(NOW + MIN));
        assert!(matches!(&h.step(&f, "t-relay", Role::Relay, &[], NOW + 2 * MIN).await.unwrap()[..], [Outcome::Verified { .. }]));
    });
}

#[test]
fn with_both_claude_accounts_spent_the_relay_goes_to_codex_with_a_binding_only_it_can_use() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        let reading = vec![reading(TWO, NOW + 86_400_000)];
        f.fail("r1", "Usage limit reached");
        let out = h.step(&f, "t-relay", Role::Relay, &reading, NOW).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { to, .. }] if to.instance == "codex" && to.model == "gpt-6.2-sol"), "{out:?}");
        // The binding is made before the move.
        assert_eq!(f.calls()[..2], ["bind codex".to_owned(), "configure t-relay codex gpt-6.2-sol".into()]);
        let token = token_in(&f.last_sent());
        assert!(f.last_sent().contains("bind_session"));
        // The token binds the first Codex session, and no other session can use it after.
        use heimdall_emergency::binding;
        binding::consume(f.data.path(), "t-relay", &token, "codex-session-1", Some("codex-mcp-client"), std::process::id() as u64, NOW + MIN).unwrap();
        assert_eq!(binding::consume(f.data.path(), "t-relay", &token, "codex-session-2", Some("codex-mcp-client"), 1, NOW + MIN).unwrap_err(), binding::SPENT);
        assert!(binding::holds(f.data.path(), "t-relay", "codex-session-1") && !binding::holds(f.data.path(), "t-relay", "codex-session-2"));
        f.answer("t-relay", NOW + 2 * MIN, "codex-mcp-client");
        // The contest is acted on first (a fresh token, once); then the check passes.
        assert!(h.step(&f, "t-relay", Role::Relay, &reading, NOW + 2 * MIN).await.unwrap().is_empty());
        assert!(f.last_sent().contains("another session presented") && token_in(&f.last_sent()) != token);
        let out = h.step(&f, "t-relay", Role::Relay, &reading, NOW + 2 * MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Verified { client: Some(c), .. }] if c.name == "codex-mcp-client"), "{out:?}");
        assert_eq!(h.journal.records().iter().find(|r| r["type"] == RECORD).unwrap()["bound"], true);
    });
}

/// Review 20 Nov (B2, sol 6): the bound Codex session goes away (its harness restarted the MCP session) and the new one
/// is refused: Heimdall issues a fresh binding into the relay's thread, at most once per binding lifetime. A token
/// someone else presented twice ends the binding and Toby is told.
#[test]
fn a_lost_binding_is_issued_again_and_a_twice_contested_one_ends_and_is_said() {
    rt().block_on(async {
        use heimdall_emergency::binding;
        let mut f = Fake::new(MAIN);
        f.providers.retain(|p| !is_claude(&p.instance) || p.instance == MAIN);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your weekly limit · resets in 30h");
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        let token = token_in(&f.last_sent());
        binding::consume(f.data.path(), "t-relay", &token, "s-1", Some("codex-mcp-client"), 99_999_999, NOW + MIN).unwrap();
        f.answer("t-relay", NOW + MIN, "codex-mcp-client");
        h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap();
        f.run("r2", "completed");
        // Nobody asks: nothing happens, even though the holder is gone.
        f.calls.lock().unwrap().clear();
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW + 2 * MIN).await.unwrap().is_empty());
        assert!(f.calls().is_empty());
        // The new Codex session is refused and asks: a fresh token goes to the thread.
        binding::want(f.data.path(), "t-relay", Some("codex-mcp-client"), NOW + 3 * MIN);
        h.step(&f, "t-relay", Role::Relay, &[], NOW + 3 * MIN).await.unwrap();
        let fresh = token_in(&f.last_sent());
        assert!(fresh != token && f.last_sent().contains("its session restarted"), "{}", f.last_sent());
        assert!(binding::pending(f.data.path(), "t-relay", NOW + 3 * MIN).is_some());
        // Two contests: the first gets a fresh token, the second ends the binding and is said.
        binding::consume(f.data.path(), "t-relay", &fresh, "intruder", Some("codex-mcp-client"), 1, NOW + 4 * MIN).unwrap();
        let _ = binding::consume(f.data.path(), "t-relay", &fresh, "s-2", Some("codex-mcp-client"), 1, NOW + 4 * MIN);
        h.step(&f, "t-relay", Role::Relay, &[], NOW + 4 * MIN).await.unwrap();
        let third = token_in(&f.last_sent());
        binding::consume(f.data.path(), "t-relay", &third, "intruder", Some("codex-mcp-client"), 1, NOW + 5 * MIN).unwrap();
        let _ = binding::consume(f.data.path(), "t-relay", &third, "s-2", Some("codex-mcp-client"), 1, NOW + 5 * MIN);
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + 5 * MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::TellUser(l)] if l.contains("twice")), "{out:?}");
        assert!(!binding::holds(f.data.path(), "t-relay", "intruder"));
    });
}

#[test]
fn a_failed_check_moves_on_to_the_next_free_harness_when_the_old_one_is_still_spent() {
    rt().block_on(async {
        let mut f = Fake::new(MAIN);
        f.providers.retain(|p| p.instance != TWO);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your weekly limit · resets in 30h");
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        assert_eq!(f.instance(), "codex");
        // Nobody answered Heimdall's tools on Codex: the main account is still spent, so straight on to Grok, with a
        // new request id (T3 drops a repeated one) and a Grok binding.
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + CHECK_MS).await.unwrap();
        assert!(matches!(&out[..], [Outcome::MovedBack(line), Outcome::Switched { to, .. }] if line.contains("moved to Codex") && line.contains("moved it on to Grok") && to.instance == "grok"), "{out:?}");
        assert_eq!(f.instance(), "grok");
        assert!(!f.calls().iter().any(|c| c.starts_with("duplicate")), "{:?}", f.calls());
        assert!(f.calls().ends_with(&["unbind".into(), "bind grok".into(), "configure t-relay grok grok-4.7-build".into(), "send t-relay".into()]), "{:?}", f.calls());
        assert!(f.last_sent().contains("bind_session"));
        // Grok fails too and nothing is left: back to the main account.
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + 2 * CHECK_MS).await.unwrap();
        assert!(matches!(&out[..], [Outcome::MovedBack(line)] if line.contains("back to the main Claude account")), "{out:?}");
        assert_eq!(f.instance(), MAIN);
        assert!(h.journal.records().iter().filter(|r| r["type"] == RECORD && r["back"] == true).count() == 2);
    });
}

/// Review 20 Nov (neon 7): a relay moved from Codex that fails its check on Grok goes back to Codex with a fresh
/// Codex binding, and a relay whose new run fails at once is undone without waiting out the check.
#[test]
fn back_on_codex_the_relay_gets_a_binding_and_an_early_failure_is_undone_at_once() {
    rt().block_on(async {
        let mut f = Fake::new("codex");
        f.providers.retain(|p| p.instance == "codex" || p.instance == "grok");
        f.view.lock().unwrap().model = "gpt-6.2-sol".into();
        let mut h = harness(&f);
        // fix1203 net: a failure with no account reason moves the relay only after `FAILING_LIMIT_MS` of them.
        keep_failing(&f, &mut h, "t-relay", "API Error: 500", NOW, "r2").await;
        assert_eq!(f.instance(), "grok");
        // Its first run on Grok fails: undone now, not in five minutes; nothing else is free, so back to Codex.
        f.fail("r3", "Provider error: API error (status 402 Payment Required): Grok Build usage balance exhausted");
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + FAILING_LIMIT_MS + MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::MovedBack(l)] if l.contains("back to Codex")), "{out:?}");
        assert_eq!(f.instance(), "codex");
        assert!(f.last_sent().contains("bind_session"), "{}", f.last_sent());
        assert!(heimdall_emergency::binding::pending(f.data.path(), "t-relay", NOW + FAILING_LIMIT_MS + MIN).is_some());
    });
}

/// Review 20 Nov (neon 2, sol 4, opus B1): a move that fails midway leaves T3 unchanged and the run unhandled, or a
/// recorded move whose resume message is sent again; never a thread moved with nothing to check.
#[test]
fn a_move_that_fails_midway_is_tried_again_or_its_message_resent() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your 5-hour limit · resets in 3h");
        f.fail.lock().unwrap().push("configure");
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW).await.is_err());
        assert_eq!(f.instance(), MAIN);
        // The next pass tries the same move again.
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { to, .. }] if to.instance == TWO), "{out:?}");
    });
    rt().block_on(async {
        let mut f = Fake::new(MAIN);
        f.providers.retain(|p| p.instance != TWO);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your weekly limit · resets in 30h");
        // The binding cannot be written: Codex is skipped for now, nothing moved; the next pass takes Grok.
        f.fail.lock().unwrap().push("bind");
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW).await.is_err());
        assert_eq!(f.instance(), MAIN);
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { to, .. }] if to.instance == "grok"), "{out:?}");
    });
    rt().block_on(async {
        let mut f = Fake::new(MAIN);
        f.providers.retain(|p| p.instance != TWO);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your weekly limit · resets in 30h");
        // Moved, but the resume message did not reach T3: the next pass sends it again, with a fresh token and id.
        f.fail.lock().unwrap().push("send");
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        assert_eq!(f.instance(), "codex");
        assert!(f.sent.lock().unwrap().is_empty());
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap().is_empty());
        assert!(f.last_sent().contains("bind_session") && f.calls().iter().filter(|c| c.starts_with("bind codex")).count() == 2);
        assert!(!f.calls().iter().any(|c| c.starts_with("duplicate")));
        f.answer("t-relay", NOW + 2 * MIN, "codex-mcp-client");
        assert!(matches!(&h.step(&f, "t-relay", Role::Relay, &[], NOW + 2 * MIN).await.unwrap()[..], [Outcome::Verified { .. }]));
    });
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your 5-hour limit · resets in 3h");
        // The move's call timed out but T3 applied it: a move, with its check.
        f.fail.lock().unwrap().push("configure-applied");
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { to, .. }] if to.instance == TWO), "{out:?}");
    });
}

/// Review 20 Nov (sol 5): no move while the thread still runs work a move would kill; it goes through once that ends.
#[test]
fn no_move_while_work_a_move_would_kill_still_runs() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your 5-hour limit · resets in 3h");
        *f.work.lock().unwrap() = Some("sub-agent 'bench'".into());
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap().is_empty());
        assert_eq!(f.instance(), MAIN);
        assert!(h.journal.records().iter().any(|r| r["type"] == "harness deferred"));
        *f.work.lock().unwrap() = None;
        assert!(matches!(&h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap()[..], [Outcome::Switched { .. }]));
    });
}

#[test]
fn one_move_per_reset_window_and_toby_is_told_once_when_nothing_is_left() {
    rt().block_on(async {
        let mut f = Fake::new(MAIN);
        f.providers.retain(|p| p.instance == MAIN || p.instance == TWO);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your 5-hour limit · resets in 2h");
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        f.answer("t-relay", NOW + MIN, "claude-code");
        h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap();
        assert_eq!(f.instance(), TWO);
        // Account 2 also runs out an hour later, before the main one resets: no second move, Toby told once.
        f.fail("r2", "You've hit your 5-hour limit · resets in 4h");
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + 60 * MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::TellUser(line)] if line.starts_with("Heimdall's agent stopped because Claude code 2 hit its 5-hour limit") && line.contains("no other account or harness is left")), "{out:?}");
        assert_eq!(f.instance(), TWO);
        f.fail("r3", "You've hit your 5-hour limit · resets in 3h");
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW + 70 * MIN).await.unwrap().is_empty(), "said once per window");
        // After the main account's reset, a new failure may move again: back to it.
        f.fail("r4", "You've hit your 5-hour limit · resets in 2h");
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + 121 * MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { to, .. }] if to.instance == MAIN), "{out:?}");
    });
}

/// Review 20 Nov (sol 8, neon 11): a failure nothing could take is looked at again when the first account is back (by
/// the live reading too), and resumed where it was when that is its own.
#[test]
fn a_stuck_thread_is_resumed_when_the_first_account_is_back_by_the_live_reading() {
    rt().block_on(async {
        let mut f = Fake::new(MAIN);
        f.providers.retain(|p| p.instance == MAIN || p.instance == TWO);
        let mut h = harness(&f);
        // Account 2 is spent by the live reading for 20 minutes; the main one hits a 72-hour limit.
        let accounts = vec![reading(TWO, NOW + 20 * MIN)];
        f.fail("r1", "You've hit your weekly limit · resets in 72h");
        let out = h.step(&f, "t-relay", Role::Relay, &accounts, NOW).await.unwrap();
        let at = agent::limits::when(NOW + 20 * MIN, NOW);
        assert!(matches!(&out[..], [Outcome::TellUser(l)] if l.contains(&format!("free at {at}"))), "{out:?}");
        // Before then: nothing; at its reset: moved there, without any new failure.
        assert!(h.step(&f, "t-relay", Role::Relay, &accounts, NOW + 10 * MIN).await.unwrap().is_empty());
        let out = h.step(&f, "t-relay", Role::Relay, &accounts, NOW + 20 * MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { to, .. }] if to.instance == TWO), "{out:?}");
    });
    rt().block_on(async {
        let mut f = Fake::new(MAIN);
        f.providers.retain(|p| p.instance == MAIN);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your 5-hour limit · resets in 2h");
        assert!(matches!(&h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap()[..], [Outcome::TellUser(_)]));
        // Its own account reset: continued there.
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + 121 * MIN).await.unwrap();
        assert_eq!(out, [Outcome::Retried]);
        assert!(f.last_sent().contains("has reset"));
        assert_eq!(f.instance(), MAIN);
    });
}

/// fix1203 net (bug note 2026-12-03T18-42-21): a failure with no account reason never moves the relay by itself. With
/// its host answering, the same thread is continued in place, at once and then after a growing wait; only a provider
/// that keeps failing for `FAILING_LIMIT_MS` moves it. Until 3 Dec a second failure moved it.
#[test]
fn a_plain_failure_is_continued_in_place_with_a_backoff_and_moves_only_after_ten_minutes() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "API Error: 500 overloaded");
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap(), [Outcome::Retried]);
        assert_eq!(f.calls(), ["send t-relay"]);
        assert_eq!(f.instance(), MAIN);
        // A good run clears it; one failure after that is again only continued.
        f.run("r2", "completed");
        h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap();
        f.fail("r3", "API Error: 500 overloaded");
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW + 2 * MIN).await.unwrap(), [Outcome::Retried]);
        // The continue failed too: it waits (`FAILING_FIRST_MS`), then is continued again, in the same place.
        f.fail("r4", "API Error: 500 overloaded");
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW + 2 * MIN + 10_000).await.unwrap(), vec![]);
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW + 2 * MIN + FAILING_FIRST_MS).await.unwrap(), [Outcome::Retried]);
        f.fail("r5", "Provider error: Provider turn failed.");
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW + 5 * MIN).await.unwrap(), [Outcome::Retried]);
        assert_eq!(f.instance(), MAIN, "never moved before ten minutes");
        assert!(!f.calls().iter().any(|c| c.starts_with("configure")), "{:?}", f.calls());
        assert!(h.relay_down("t-relay").is_none());
        // Ten minutes of failures with the host answering: moved.
        f.fail("r6", "API Error: 500 overloaded");
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + 2 * MIN + FAILING_LIMIT_MS).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { to, .. }] if to.instance == TWO), "{out:?}");
        assert!(f.last_sent().contains("it kept failing for 10 minutes"), "{}", f.last_sent());
    });
}

/// Bug note 2026-11-22T13-30-45: the main account's login expired; the relay moved to Claude code 2 and the crewmates
/// stayed on the dead account. Review 23 Nov (blocker): one sign-in failure is known to be transient (bug note
/// 2026-10-24T23-34-21), so a move off it asks every other crewmate and task to follow (`Port::evacuate`) only once the
/// account is dead: a second thread failed on it, or a crewmate's retry after `AUTH_RETRY_MS` failed too.
#[test]
fn a_dead_sign_in_moves_the_thread_and_every_crewmate_and_task_on_that_account_follows() {
    const DEAD: &str = "Failed to authenticate: this login reached its time limit and cannot be renewed";
    const RETRY: u64 = crate::workers::AUTH_RETRY_MS;
    rt().block_on(async {
        // The relay alone: moved by itself at once (night1130 relay-switch, bug note 2026-11-30T07-24-00: a sign-in that
        // cannot be renewed is no glitch, so it is not continued there first); one thread's failure asks nobody else
        // to follow.
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", DEAD);
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        assert!(!f.sent.lock().unwrap().iter().any(|m| m.starts_with("Your last run failed.")), "no retry on the dead account");
        assert!(matches!(&out[..], [Outcome::Switched { to, .. }] if to.instance == TWO), "{out:?}");
        assert!(!f.calls().iter().any(|c| c.starts_with("evacuate")), "one thread's hiccup moves nobody else: {:?}", f.calls());
        assert!(f.last_sent().contains("sign-in failed"), "{}", f.last_sent());
        // A crewmate's own first failure: no move, a retry where it is after AUTH_RETRY_MS (as a task's).
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", DEAD);
        assert!(h.step(&f, "t-crew", Role::Crew, &[], NOW).await.unwrap().is_empty(), "waits for its retry");
        assert!(h.step(&f, "t-crew", Role::Crew, &[], NOW + RETRY - 1).await.unwrap().is_empty());
        assert!(!f.calls().iter().any(|c| c.starts_with("configure") || c.starts_with("evacuate")), "{:?}", f.calls());
        assert_eq!(h.step(&f, "t-crew", Role::Crew, &[], NOW + RETRY).await.unwrap(), [Outcome::Retried]);
        assert!(f.calls().contains(&"send t-crew".to_string()) && f.last_sent().contains("sign-in"), "{:?}", f.calls());
        // The retry worked: the episode is over, and a later single failure starts a new one (no move).
        f.run("r2", "completed");
        assert!(h.step(&f, "t-crew", Role::Crew, &[], NOW + RETRY + MIN).await.unwrap().is_empty());
        f.fail("r3", DEAD);
        assert!(h.step(&f, "t-crew", Role::Crew, &[], NOW + RETRY + 2 * MIN).await.unwrap().is_empty(), "a fresh episode waits again");
        assert!(!f.calls().iter().any(|c| c.starts_with("configure")), "{:?}", f.calls());
        // Its retry fails too: the account is dead, the crewmate moves and the rest follow.
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", DEAD);
        h.step(&f, "t-crew", Role::Crew, &[], NOW).await.unwrap();
        assert_eq!(h.step(&f, "t-crew", Role::Crew, &[], NOW + RETRY).await.unwrap(), [Outcome::Retried]);
        f.fail("r2", DEAD);
        let out = h.step(&f, "t-crew", Role::Crew, &[], NOW + RETRY + MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { to, .. }, Outcome::SignedOut { instance, to: t2, moved }]
            if to.instance == TWO && instance == MAIN && t2.instance == TWO && moved == &["crewmate Hub (t-hub)".to_string()]), "{out:?}");
        assert!(f.calls().contains(&format!("evacuate {MAIN} {TWO}")), "{:?}", f.calls());
        let evac = h.journal.records().into_iter().find(|r| r["type"] == "harness evacuate").expect("journaled");
        assert_eq!((evac["from"].as_str(), evac["to"].as_str()), (Some(MAIN), Some(TWO)));
        assert!(h.journal.records().iter().any(|r| r["type"] == "harness sign-in dead" && r["evidence"] == "its retry failed too"));
        // A second thread failing on the same sign-in (the first, read again, still failing): dead at once.
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", DEAD);
        assert!(h.step(&f, "t-crew", Role::Crew, &[], NOW).await.unwrap().is_empty());
        f.fail("r9", DEAD);
        let out = h.step(&f, "t-other", Role::Crew, &[], NOW + MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { .. }, Outcome::SignedOut { .. }]), "{out:?}");
        // A failure older than SIGN_IN_WINDOW_MS is no evidence.
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", DEAD);
        h.step(&f, "t-crew", Role::Crew, &[], NOW).await.unwrap();
        f.fail("r9", DEAD);
        assert!(h.step(&f, "t-other", Role::Crew, &[], NOW + SIGN_IN_WINDOW_MS + MIN).await.unwrap().is_empty(), "an old failure counts for nothing");
        assert!(!f.calls().iter().any(|c| c.starts_with("configure")), "{:?}", f.calls());
        // A plain failure for ten minutes moves the relay but asks nobody else to follow.
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        let out = keep_failing(&f, &mut h, "t-relay", "API Error: 500 overloaded", NOW, "r2").await;
        assert!(matches!(&out[..], [Outcome::Switched { .. }]), "{out:?}");
        assert!(!f.calls().iter().any(|c| c.starts_with("evacuate")));
        // A crewmate's plain failure stays the crew's to resume.
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "API Error: 500 overloaded");
        assert!(h.step(&f, "t-crew", Role::Crew, &[], NOW).await.unwrap().is_empty());
    });
}

/// Review 23 Nov (blocker): the first thread worked again on the account (a later run that did not fail, read live):
/// another thread's failure then is a first failure, not evidence, and moves nobody.
#[test]
fn a_sign_in_that_worked_again_is_no_evidence() {
    const DEAD: &str = "Failed to authenticate: OAuth session expired and could not be refreshed";
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", DEAD);
        h.step(&f, "t-crew", Role::Crew, &[], NOW).await.unwrap();
        // Read live, t-crew has a later run going on the same account (the fake has one view for every thread):
        // t-other's failure, re-checking t-crew, finds it working. Here t-other's own run is that later one failing.
        f.run("r2", "running");
        let mut h2 = Harness::open(f.data.path());
        h2.state.sign_in.insert(MAIN.into(), vec![SignInFail { thread: "t-crew".into(), run: "r1".into(), at_ms: NOW }]);
        assert_eq!(h2.failing_elsewhere(&f, MAIN, "t-other", NOW + MIN).await, None, "t-crew works again");
        assert!(h2.state.sign_in[MAIN].is_empty(), "and its record is dropped");
        // Still failing on its own run: evidence.
        f.fail("r1", DEAD);
        h2.state.sign_in.insert(MAIN.into(), vec![SignInFail { thread: "t-crew".into(), run: "r1".into(), at_ms: NOW }]);
        assert_eq!(h2.failing_elsewhere(&f, MAIN, "t-other", NOW + MIN).await.as_deref(), Some("t-crew"));
        drop(h);
    });
}

/// Review 23 Nov (blocker): a dead sign-in with no other account free leaves the crewmate retrying where it is every
/// `AUTH_RETRY_MS` (it may be signed in again meanwhile), never stalled until the first account resets; said once.
#[test]
fn a_dead_sign_in_with_nowhere_to_go_keeps_retrying_where_it_is() {
    const DEAD: &str = "Failed to authenticate: OAuth session expired and could not be refreshed";
    const RETRY: u64 = crate::workers::AUTH_RETRY_MS;
    rt().block_on(async {
        let mut f = Fake::new(MAIN);
        f.providers = vec![provider(MAIN, &["claude-opus-5-5"], true)];
        let mut h = harness(&f);
        f.fail("r1", DEAD);
        h.step(&f, "t-crew", Role::Crew, &[], NOW).await.unwrap();
        assert_eq!(h.step(&f, "t-crew", Role::Crew, &[], NOW + RETRY).await.unwrap(), [Outcome::Retried]);
        f.fail("r2", DEAD);
        let out = h.step(&f, "t-crew", Role::Crew, &[], NOW + RETRY + MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::TellUser(_)]), "{out:?}");
        let sends = |f: &Fake| f.calls().iter().filter(|c| c.as_str() == "send t-crew").count();
        assert_eq!(sends(&f), 1);
        assert!(h.step(&f, "t-crew", Role::Crew, &[], NOW + RETRY + 2 * MIN).await.unwrap().is_empty(), "waits");
        // AUTH_RETRY_MS later: continued where it is again, not left until the account's half hour is out.
        let out = h.step(&f, "t-crew", Role::Crew, &[], NOW + 2 * RETRY + 2 * MIN).await.unwrap();
        assert_eq!(out, [Outcome::Retried], "{:?}", f.calls());
        assert_eq!(sends(&f), 2);
        // Fails again: tried again later, Toby not told twice.
        f.fail("r3", DEAD);
        let out = h.step(&f, "t-crew", Role::Crew, &[], NOW + 2 * RETRY + 3 * MIN).await.unwrap();
        assert!(out.is_empty(), "{out:?}");
        assert_eq!(h.step(&f, "t-crew", Role::Crew, &[], NOW + 3 * RETRY + 4 * MIN).await.unwrap(), [Outcome::Retried]);
    });
}

/// Bug note 2026-11-22T13-30-45: a crewmate asked to follow, whose run stopped on the dead sign-in, is resumed where it
/// was moved (as a limit's run is).
#[test]
fn an_asked_move_off_a_dead_sign_in_resumes_the_stopped_run() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "Failed to authenticate: OAuth session expired and could not be refreshed");
        ask_move("t-follow", Asked { instance: TWO.into(), model: None, effort: None, at_ms: NOW });
        let out = h.step(&f, "t-follow", Role::Crew, &[], NOW).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { to, .. }] if to.instance == TWO), "{out:?}");
        assert!(f.calls().contains(&"send t-follow".to_string()), "{:?}", f.calls());
        assert!(asked_move("t-follow").is_none());
    });
}

/// Review 20 Nov (neon 13): another Claude account keeps the selection's options (its effort); another harness does not.
#[test]
fn the_effort_goes_with_a_move_to_another_claude_account_only() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        f.view.lock().unwrap().options = Some(json!({"effort":"high"}));
        let mut h = harness(&f);
        f.fail("r1", "You've hit your 5-hour limit · resets in 3h");
        h.step(&f, "t-crew", Role::Crew, &[], NOW).await.unwrap();
        assert!(f.calls().contains(&format!("configure t-crew {TWO} claude-opus-5-5 {{\"effort\":\"high\"}}")), "{:?}", f.calls());
        let reading = vec![reading(TWO, NOW + 86_400_000)];
        let f = Fake::new(MAIN);
        f.view.lock().unwrap().options = Some(json!({"effort":"high"}));
        let mut h = harness(&f);
        f.fail("r1", "You've hit your 5-hour limit · resets in 3h");
        h.step(&f, "t-crew", Role::Crew, &reading, NOW).await.unwrap();
        assert!(f.calls().contains(&"configure t-crew codex gpt-6.2-sol".to_owned()), "{:?}", f.calls());
    });
}

#[test]
fn a_crew_thread_moves_without_a_binding_and_is_checked_by_its_next_run() {
    rt().block_on(async {
        let mut f = Fake::new(MAIN);
        f.providers.retain(|p| p.instance != TWO);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your weekly limit · resets in 30h");
        h.step(&f, "t-crew", Role::Crew, &[], NOW).await.unwrap();
        assert_eq!(f.instance(), "codex");
        assert!(!f.calls().iter().any(|c| c.starts_with("bind") || c == "unbind"));
        assert!(!f.last_sent().contains("islands_list") && !f.last_sent().contains("bind_session"));
        // A new run waiting on a question counts as started (review 20 Nov, neon 11).
        f.run("r2", "waiting");
        assert!(matches!(&h.step(&f, "t-crew", Role::Crew, &[], NOW + MIN).await.unwrap()[..], [Outcome::Verified { client: None, .. }]));
    });
}

#[test]
fn a_closed_t3_is_reopened_and_said_plainly_and_an_outage_is_said_once() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        *f.up.lock().unwrap() = false;
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap(), [Outcome::Reopened("T3 Code had closed, so Heimdall opened it again.".into())]);
        // Not reopening: said once, then quiet until it answers again; one reopen attempt per REOPEN_MS for all threads.
        let mut f = Fake::new(MAIN);
        f.reopens = false;
        *f.up.lock().unwrap() = false;
        let mut h = harness(&f);
        assert!(matches!(&h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap()[..], [Outcome::Unreachable(l)] if l.contains("did not open again")));
        assert!(h.step(&f, "t-crew-1", Role::Crew, &[], NOW).await.unwrap().is_empty());
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap().is_empty());
        assert_eq!(f.calls().iter().filter(|c| *c == "reopen").count(), 1, "{:?}", f.calls());
        assert_eq!(h.journal.records().iter().filter(|r| r["type"] == "t3 unreachable").count(), 1);
        h.step(&f, "t-relay", Role::Relay, &[], NOW + REOPEN_MS).await.unwrap();
        assert_eq!(f.calls().iter().filter(|c| *c == "reopen").count(), 2);
        *f.up.lock().unwrap() = true;
        h.step(&f, "t-relay", Role::Relay, &[], NOW + REOPEN_MS + MIN).await.unwrap();
        *f.up.lock().unwrap() = false;
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW + REOPEN_MS + 2 * MIN).await.unwrap().len(), 1, "a new outage is said again");
        // Not installed: said, never opened.
        let mut f = Fake::new(MAIN);
        f.installed = false;
        *f.up.lock().unwrap() = false;
        let mut h = harness(&f);
        assert!(matches!(&h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap()[..], [Outcome::Unreachable(l)] if l.contains("not installed")));
        assert!(!f.calls().contains(&"reopen".to_owned()));
    });
}

/// Review 20 Nov (neon 9, sol 10, opus N3): a T3 that is open but refuses Heimdall is said once and never reopened.
#[test]
fn a_t3_that_refuses_heimdall_is_said_once_and_never_reopened() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        *f.refused.lock().unwrap() = Some("T3_AUTH_REQUIRED: Connect T3 · click".into());
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Unreachable(l)] if l.contains("refuses") && l.contains("T3_AUTH_REQUIRED")), "{out:?}");
        assert!(h.step(&f, "t-crew", Role::Crew, &[], NOW).await.unwrap().is_empty());
        assert!(!f.calls().contains(&"reopen".to_owned()));
    });
    assert_eq!(reach_of("T3_UNAVAILABLE: transport failed; rediscover before retrying"), Reach::Closed);
    assert_eq!(reach_of("T3_TIMEOUT: no answer within 5000 ms"), Reach::Closed);
    assert!(matches!(reach_of("T3_UNAVAILABLE: connect T3 Code in Setup first"), Reach::Refused(_)));
    assert!(matches!(reach_of("T3_AUTH_REQUIRED: Connect T3 · click"), Reach::Refused(_)));
}

#[test]
fn the_state_survives_a_restart() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        f.fail("r1", "You've hit your 5-hour limit · resets in 2h");
        harness(&f).step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        // A new Harness (Heimdall restarted) still waits for the same move's check and undoes it at its deadline.
        let out = harness(&f).step(&f, "t-relay", Role::Relay, &[], NOW + CHECK_MS).await.unwrap();
        assert!(matches!(&out[..], [Outcome::MovedBack(_), ..]), "{out:?}");
    });
    // A crash between the record and the move: the record is on disk before T3 is asked.
    rt().block_on(async {
        let f = Fake::new(MAIN);
        f.fail("r1", "You've hit your 5-hour limit · resets in 2h");
        f.fail.lock().unwrap().push("configure");
        let mut h = harness(&f);
        let _ = h.step(&f, "t-relay", Role::Relay, &[], NOW).await;
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(f.data.path().join("harness/state.json")).unwrap()).unwrap();
        assert!(saved["threads"]["t-relay"]["pending"].is_null(), "a move T3 refused leaves no record");
        assert!(saved["threads"]["t-relay"]["handled_run"].is_null(), "and its run unhandled");
    });
}

#[test]
fn t3_reads_become_views_and_providers() {
    let read = json!({"thread":{"providerInstanceId":"codex","status":"failed","latestRunId":"r2"},
        "recentRuns":[{"runId":"r2","status":"failed","model":"gpt-6.2-sol","ordinal":2,"startedAt":"x"},{"runId":"r1","status":"completed","model":"gpt-6.2-sol","ordinal":1,"startedAt":"x"}],
        "items":[{"type":"assistant_message","text":"working"},{"type":"error","text":"Usage limit reached"}]});
    let v = view_of(&read);
    assert_eq!((v.instance.as_str(), v.model.as_str(), v.run.as_deref(), v.state.as_str(), v.error.as_deref()), ("codex", "gpt-6.2-sol", Some("r2"), "failed", Some("Usage limit reached")));
    let caps = json!({"providers":[{"providerInstanceId":"claudeAgent","models":[{"id":"a"},{"id":"b","isDefault":true}]},
        {"providerInstanceId":"cursor","models":[{"id":"x"}],"constraints":["Provider instance is disabled."]},
        {"providerInstanceId":"grok","models":[{"id":"g1"},{"id":"g2","default":true}]}]});
    let p = providers_of(&caps);
    assert_eq!((p[0].enabled, p[0].default_model.as_deref(), p[1].enabled, p[2].default_model.as_deref()), (true, Some("b"), false, Some("g2")));
}

/// Review 20 Nov (neon 5, sol 9, opus S6): only the failed run's own items explain it; T3's usage-limit notice (with
/// its exact reset in the id) counts; a working reply that talks about quotas does not; the thread's own model field.
#[test]
fn a_failure_is_read_from_its_own_run_its_notice_and_never_from_prose() {
    let reset_s = NOW / 1000 + 6 * 3600;
    let read = json!({"thread":{"providerInstanceId":"claudeAgent_claude_code_2","status":"failed","latestRunId":"r3","model":"claude-opus-5-5","modelSelection":{"options":{"effort":"high"}}},
        "recentRuns":[{"runId":"r3","status":"failed","ordinal":3,"startedAt":"x"}],
        "items":[
            {"type":"error","runId":"r1","text":"You've hit your weekly limit · resets in 72h"},
            {"type":"system_notice","runId":"r3","title":"Usage limit reached","text":"Claude usage limit reached. This turn is paused until the 5-hour limit resets in 6h.",
             "itemId":format!("turn-item:usage-limit%3Aprovider%3AclaudeAgent%3Afive_hour%3A{reset_s}")}]});
    let v = view_of(&read);
    assert_eq!((v.model.as_str(), v.options.clone()), ("claude-opus-5-5", Some(json!({"effort":"high"}))));
    let error = v.error.clone().unwrap();
    assert!(!error.contains("72h"), "the older run's error is not this run's: {error}");
    assert_eq!(classify(&v, NOW), Some(Trouble::UsageLimit { run: "r3".into(), window: "5-hour".into(), reset_ms: Some(reset_s * 1000) }));
    // A failed run whose reply discusses RESOURCE_EXHAUSTED handling is a plain failure, not a spent account.
    let prose = json!({"thread":{"providerInstanceId":"claudeAgent","status":"failed","latestRunId":"r9"},
        "recentRuns":[{"runId":"r9","status":"failed","model":"claude-opus-5-5","ordinal":9,"startedAt":"x"}],
        "items":[{"type":"assistant_message","runId":"r9","text":"RESOURCE_EXHAUSTED handling in client.rs now retries; usage_limit_reached is mapped too."}]});
    let v = view_of(&prose);
    assert_eq!(v.error, None);
    assert!(matches!(classify(&v, NOW), Some(Trouble::Failed { .. })));
    // The harness's own error reply still counts; a spent prepaid balance moves like a limit.
    let own = json!({"thread":{"providerInstanceId":"grok","status":"failed","latestRunId":"r2"},
        "recentRuns":[{"runId":"r2","status":"failed","model":"grok-4.7-build","ordinal":2,"startedAt":"x"}],
        "items":[{"type":"error","runId":"r2","text":"Provider error: API error (status 402 Payment Required): Grok Build usage balance exhausted"}]});
    assert!(matches!(classify(&view_of(&own), NOW), Some(Trouble::UsageLimit { window, .. }) if window == "balance"));
}

/// ---- t3native ---- integration 20 Nov: a move goes to the relay-only journal as a `harness` record, whole.
#[cfg(feature = "relay-only")]
#[test]
fn a_move_becomes_a_harness_record_in_the_journal() {
    let record = serde_json::json!({"type": RECORD, "thread": "relay-1", "from": {"instance": "claudeAgent"}, "to": {"instance": "codex"}, "why": "usage limit"});
    let r = journal_record(&record);
    assert_eq!(r.kind, heimdall_journal::Kind::Harness);
    assert_eq!(r.thread.as_deref(), Some("relay-1"));
    assert_eq!(r.text, "harness switch: usage limit");
    assert_eq!(r.data, record);
}


/// Integration review 21 Nov (F04): Claude Code ends a turn its limit refused as "completed", the limit its reply; the
/// relay's own failover stands aside for this engine, so the engine must move it. A completed reply that only talks
/// about quotas is no failure.
#[test]
fn a_completed_run_whose_reply_is_the_usage_limit_is_moved_and_an_ordinary_one_is_not() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        {
            let mut v = f.view.lock().unwrap();
            v.run = Some("r1".into());
            v.state = "completed".into();
            v.error = Some("You've hit your 5-hour limit · resets in 3h".into());
        }
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { .. }]), "{out:?}");
        assert_eq!(f.instance(), TWO);
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.run("r1", "completed"); // its reply discussed quotas; `failure_text` kept nothing
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap().is_empty());
        assert!(!f.calls().iter().any(|c| c.starts_with("configure") || c.starts_with("send")), "{:?}", f.calls());
    });
}

/// Integration review 21 Nov (F05): a crewmate's plain failure is the crew's to resume (through its inbox); the engine
/// sends nothing, so a failed crew turn is never continued twice.
#[test]
fn a_crewmates_plain_failure_is_left_to_the_crew() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "Process exited with code 1");
        assert!(h.step(&f, "t-crew", Role::Crew, &[], NOW).await.unwrap().is_empty());
        f.fail("r2", "Process exited with code 1");
        assert!(h.step(&f, "t-crew", Role::Crew, &[], NOW + MIN).await.unwrap().is_empty());
        assert!(f.calls().is_empty(), "{:?}", f.calls());
    });
}

/// Integration review 21 Nov (F03): every run a step starts is handed to the caller, so the relay's answer after a
/// retry or a move is followed and spoken; the selection it runs on comes with it.
#[test]
fn the_runs_a_step_starts_are_handed_to_the_caller() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "Process exited with code 1");
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        let started = h.take_started();
        assert_eq!(started.len(), 1, "{started:?}");
        assert_eq!((started[0].thread.as_str(), started[0].role, started[0].run.as_deref(), started[0].on.instance.as_str()), ("t-relay", Role::Relay, Some("sent-run-1"), MAIN));
        f.fail("r2", "You've hit your 5-hour limit · resets in 3h");
        h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap();
        let started = h.take_started();
        assert_eq!(started.iter().map(|s| s.on.instance.as_str()).collect::<Vec<_>>(), vec![TWO]);
        assert!(h.take_started().is_empty());
    });
}

/// Integration review 21 Nov (F22): the quota is read only when a decision needs it, never on a quiet pass.
#[test]
fn the_quota_is_read_only_when_a_decision_needs_it() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let read = || { reads.fetch_add(1, std::sync::atomic::Ordering::AcqRel); vec![] };
        f.run("r1", "running");
        for i in 0..5 { h.step_reading(&f, "t-relay", Role::Relay, &read, NOW + i * MIN).await.unwrap(); }
        assert_eq!(reads.load(std::sync::atomic::Ordering::Acquire), 0);
        f.fail("r1", "You've hit your 5-hour limit · resets in 3h");
        h.step_reading(&f, "t-relay", Role::Relay, &read, NOW + 6 * MIN).await.unwrap();
        assert_eq!(reads.load(std::sync::atomic::Ordering::Acquire), 1);
    });
}

/// Integration review 21 Nov (F23): a move held back by live work is journaled once per hold, not on every pass.
#[test]
fn a_held_move_is_journaled_once_per_hold() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        *f.work.lock().unwrap() = Some("background command 'cargo build'".into());
        f.fail("r1", "You've hit your 5-hour limit · resets in 3h");
        for i in 0..4 { h.step(&f, "t-relay", Role::Relay, &[], NOW + i * MIN).await.unwrap(); }
        assert_eq!(h.journal.records().iter().filter(|r| r["type"] == "harness deferred").count(), 1);
        assert_eq!(f.instance(), MAIN);
        *f.work.lock().unwrap() = None;
        h.step(&f, "t-relay", Role::Relay, &[], NOW + 5 * MIN).await.unwrap();
        assert_eq!(f.instance(), TWO);
    });
}

/// Integration review 21 Nov (F24): a move recorded but never applied (a quit between the record and T3's change) is
/// applied before its message, which would otherwise claim a switch that never happened; a resend without a new token
/// keeps one request id, so a lost answer never makes a second turn.
#[test]
fn a_recorded_move_t3_never_applied_is_made_before_its_message() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your 5-hour limit · resets in 3h");
        f.fail.lock().unwrap().push("send");
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        assert_eq!(f.instance(), TWO);
        // As if the app had quit before T3 took the move: T3 still runs it where it was.
        f.view.lock().unwrap().instance = MAIN.into();
        let before = f.calls().len();
        h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap();
        let calls = f.calls()[before..].to_vec();
        assert_eq!(calls, vec![format!("configure t-relay {TWO} claude-opus-5-5"), "send t-relay".to_owned()], "{calls:?}");
        assert_eq!(f.instance(), TWO);
        let request = f.requests.lock().unwrap().last().cloned().unwrap();
        assert_eq!(request, format!("heimdall-harness-t-relay-r1-{TWO}"), "the same request id as the first try");
    });
}

/// Review r3 (sol B10): while another Heimdall listens, Heimdall T3 wakes its agent only on Toby's own input. A failed
/// relay run is then neither retried nor moved with a message, a move's resend waits, and nothing is said into the
/// relay; once the quiet ends, the same failed run is continued as before. A new turn Toby started there meanwhile
/// replaces the failed one, and nothing is sent for it.
#[test]
fn a_failed_relay_run_waits_for_the_quiet_to_end_before_anything_wakes_the_agent() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        *f.quiet.lock().unwrap() = true;
        f.fail("r1", "Process exited with code 1");
        for i in 0..3 { assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW + i * MIN).await.unwrap().is_empty()); }
        assert!(f.sent.lock().unwrap().is_empty() && f.calls().is_empty(), "nothing woke the relay: {:?}", f.calls());
        assert!(h.take_started().is_empty());
        assert_eq!(h.journal.records().iter().filter(|r| r["type"] == "harness held").count(), 1, "journaled once per hold");
        // A usage limit while quiet: no move with its message either.
        f.fail("r2", "You've hit your 5-hour limit · resets in 3h");
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW + 4 * MIN).await.unwrap().is_empty());
        assert_eq!(f.instance(), MAIN);
        assert!(f.sent.lock().unwrap().is_empty());
        // The quiet ends: the failed run is moved and resumed, its continuation handed back after r2.
        *f.quiet.lock().unwrap() = false;
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + 5 * MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { to, .. }] if to.instance == TWO), "{out:?}");
        let started = h.take_started();
        assert_eq!((started.len(), started[0].after.as_deref()), (1, Some("r2")));
    });
    // Toby's own new turn while quiet replaces the failed one: nothing is ever sent for the old failure.
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        *f.quiet.lock().unwrap() = true;
        f.fail("r1", "Process exited with code 1");
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        f.run("r-toby", "completed");
        h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap();
        *f.quiet.lock().unwrap() = false;
        assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW + 2 * MIN).await.unwrap().is_empty());
        assert!(f.sent.lock().unwrap().is_empty(), "{:?}", f.sent.lock().unwrap());
    });
    // A move whose message did not reach T3 is not resent while quiet, and its check does not run out meanwhile.
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your 5-hour limit · resets in 3h");
        f.fail.lock().unwrap().push("send");
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        assert_eq!(f.instance(), TWO);
        *f.quiet.lock().unwrap() = true;
        for i in 1..20 { assert!(h.step(&f, "t-relay", Role::Relay, &[], NOW + i * MIN).await.unwrap().is_empty()); }
        assert!(f.sent.lock().unwrap().is_empty() && f.instance() == TWO, "no resend, no move back while quiet");
        *f.quiet.lock().unwrap() = false;
        h.step(&f, "t-relay", Role::Relay, &[], NOW + 20 * MIN).await.unwrap();
        assert_eq!(f.sent.lock().unwrap().len(), 1, "resent once the quiet ended");
        assert_eq!(f.instance(), TWO);
    });
    // Crewmates are not Heimdall T3's agent: the quiet does not hold their moves.
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        *f.quiet.lock().unwrap() = true;
        f.fail("r1", "You've hit your 5-hour limit · resets in 3h");
        let out = h.step(&f, "t-crew", Role::Crew, &[], NOW).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { .. }]), "{out:?}");
    });
}

/// Review r3 (neon S6b): a moved crewmate's resume waits in its inbox (paused, or not delivered yet). Its check waits for
/// the delivery instead of running out and moving a healthy target back; once delivered, the new run confirms it.
#[test]
fn a_crewmates_held_resume_never_fails_its_moves_check() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "stream error: usage_limit_reached (codexErrorInfo)");
        let out = h.step(&f, "t-crew", Role::Crew, &[], NOW).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { to, .. }] if to.instance == TWO), "{out:?}");
        *f.held.lock().unwrap() = true;
        for i in 1..=12 { assert!(h.step(&f, "t-crew", Role::Crew, &[], NOW + i * CHECK_MS).await.unwrap().is_empty()); }
        assert_eq!(f.instance(), TWO, "not moved back while its resume waits");
        assert!(h.state.threads["t-crew"].pending.is_some());
        // Delivered (unpaused): its run starts there and checks the move.
        *f.held.lock().unwrap() = false;
        f.run("r2", "running");
        let out = h.step(&f, "t-crew", Role::Crew, &[], NOW + 13 * CHECK_MS).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Verified { .. }]), "{out:?}");
    });
}

/// Review r3 (neon S5): every run a step starts names the failed run it continues, so the relay settles that run's open
/// input by run, whichever of the two (the engine's move, the run's follower) sees the failure first.
#[test]
fn a_started_run_names_the_failed_run_it_continues() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "Process exited with code 1");
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        assert_eq!(h.take_started()[0].after.as_deref(), Some("r1"), "the retry");
        f.fail("r2", "You've hit your 5-hour limit · resets in 3h");
        h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap();
        assert_eq!(h.take_started()[0].after.as_deref(), Some("r2"), "the move's resume");
    });
}

/// Review r3 (sol B10): a lost Codex binding is not issued again into the relay while Heimdall T3 is quiet; once the quiet
/// ends, the fresh token goes.
#[test]
fn a_lost_binding_waits_for_the_quiet_to_end() {
    rt().block_on(async {
        use heimdall_emergency::binding;
        let mut f = Fake::new(MAIN);
        f.providers.retain(|p| !is_claude(&p.instance) || p.instance == MAIN);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your weekly limit · resets in 30h");
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        let token = token_in(&f.last_sent());
        binding::consume(f.data.path(), "t-relay", &token, "s-1", Some("codex-mcp-client"), 99_999_999, NOW + MIN).unwrap();
        f.answer("t-relay", NOW + MIN, "codex-mcp-client");
        h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap();
        f.run("r2", "completed");
        binding::want(f.data.path(), "t-relay", Some("codex-mcp-client"), NOW + 3 * MIN);
        *f.quiet.lock().unwrap() = true;
        let sent = f.sent.lock().unwrap().len();
        h.step(&f, "t-relay", Role::Relay, &[], NOW + 3 * MIN).await.unwrap();
        assert_eq!(f.sent.lock().unwrap().len(), sent, "nothing sent while quiet");
        *f.quiet.lock().unwrap() = false;
        h.step(&f, "t-relay", Role::Relay, &[], NOW + 4 * MIN).await.unwrap();
        assert!(f.last_sent().contains("its session restarted") && token_in(&f.last_sent()) != token, "{}", f.last_sent());
    });
}

// ---- n1122/misc: moves asked for by name (bug note 2026-11-20T09-01-25) ----

/// 20 Nov: the second Claude account had its weekly quota back and Toby's rule is to move the crew to it first, with no
/// way to ask. A move asked for by name is made by the engine: in place through T3, the effort carried between Claude
/// accounts, journaled as a harness switch, the account counted free again; never during a turn or while work a move
/// would kill runs, and shown waiting until then, over a restart too; a run stopped on a limit is resumed there, a
/// plain failure is the crew's to resume.
#[test]
fn a_move_asked_by_name_goes_through_the_engine() {
    let to = |instance: &str| Asked { instance: instance.into(), model: None, effort: None, at_ms: NOW };
    let f = Fake::new(MAIN);
    f.view.lock().unwrap().options = Some(json!({"effort": "high"}));
    let mut h = harness(&f);
    assert!(has_engine());
    h.state.spent.insert(TWO.into(), NOW + 60 * MIN);
    ask_move("t-asked-1", to(TWO));
    assert_eq!(rt().block_on(h.step(&f, "t-asked-1", Role::Crew, &[], NOW)).unwrap(), vec![]);
    assert_eq!(f.instance(), MAIN, "never during its turn");
    f.run("r1", "completed");
    *f.work.lock().unwrap() = Some("a sub-agent".into());
    assert_eq!(rt().block_on(h.step(&f, "t-asked-1", Role::Crew, &[], NOW)).unwrap(), vec![]);
    assert_eq!(f.instance(), MAIN, "held back by live work");
    assert_eq!(asked_move("t-asked-1"), Some(to(TWO)), "crew_status still sees it waiting");
    // A restart: the engine's state hands it back.
    asks().remove("t-asked-1");
    let mut h = harness(&f);
    rt().block_on(h.step(&f, "t-asked-1", Role::Crew, &[], NOW)).unwrap();
    assert_eq!(asked_move("t-asked-1"), Some(to(TWO)), "kept over a restart");
    *f.work.lock().unwrap() = None;
    let out = rt().block_on(h.step(&f, "t-asked-1", Role::Crew, &[], NOW + MIN)).unwrap();
    assert_eq!(out, vec![Outcome::Switched { from: Selection { instance: MAIN.into(), model: "claude-opus-5-5".into() }, to: Selection { instance: TWO.into(), model: "claude-opus-5-5".into() } }]);
    assert_eq!(f.calls(), vec![format!("configure t-asked-1 {TWO} claude-opus-5-5 {{\"effort\":\"high\"}}")], "moved in place, nothing sent");
    assert!(asked_move("t-asked-1").is_none() && !h.state.spent.contains_key(TWO), "settled, and the account is free");
    assert!(h.journal.records().iter().any(|r| r["type"] == RECORD && r["asked"] == true && r["to"]["instance"] == TWO));
    // Again: already there, nothing to do.
    ask_move("t-asked-1", to(TWO));
    assert_eq!(rt().block_on(h.step(&f, "t-asked-1", Role::Crew, &[], NOW + 2 * MIN)).unwrap(), vec![]);
    assert_eq!(f.calls().len(), 1);
    assert!(asked_move("t-asked-1").is_none());

    // Review 22 Nov N9: an ask taken back (its crewmate retired) goes from the engine's kept state too.
    let f = Fake::new(MAIN);
    let mut h = harness(&f);
    ask_move("t-asked-dropped", to(TWO));
    rt().block_on(h.step(&f, "t-asked-dropped", Role::Crew, &[], NOW)).unwrap();
    drop_move("t-asked-dropped");
    f.run("r1", "completed");
    rt().block_on(h.step(&f, "t-asked-dropped", Role::Crew, &[], NOW + MIN)).unwrap();
    assert!(f.instance() == MAIN && asked_move("t-asked-dropped").is_none() && h.state.threads.get("t-asked-dropped").and_then(|t| t.asked.clone()).is_none());

    // A crewmate stopped on its usage limit: moved, resumed once, and the same failed run is not moved again.
    let f = Fake::new(MAIN);
    f.fail("r9", "You've hit your weekly limit · resets Nov 9 at 1pm");
    let mut h = harness(&f);
    ask_move("t-asked-2", to(TWO));
    rt().block_on(h.step(&f, "t-asked-2", Role::Crew, &[], NOW)).unwrap();
    assert_eq!(f.instance(), TWO);
    assert!(f.last_sent().contains("as asked"), "{}", f.last_sent());
    assert_eq!(rt().block_on(h.step(&f, "t-asked-2", Role::Crew, &[], NOW + MIN)).unwrap(), vec![], "the stopped run is handled");
    assert_eq!(f.sent.lock().unwrap().len(), 1);

    // A plain failure: moved, and the crew resumes it, not the engine too.
    let f = Fake::new(MAIN);
    f.fail("r5", "Process exited with code 1");
    let mut h = harness(&f);
    ask_move("t-asked-4", to(TWO));
    rt().block_on(h.step(&f, "t-asked-4", Role::Crew, &[], NOW)).unwrap();
    assert_eq!(f.instance(), TWO);
    assert!(f.sent.lock().unwrap().is_empty(), "one owner of a crew turn's resume");

    // A model and effort asked with the account go with the move.
    let f = Fake::new(MAIN);
    f.run("r1", "completed");
    let mut h = harness(&f);
    ask_move("t-asked-5", Asked { model: Some("gpt-6.2-sol".into()), effort: Some("low".into()), ..to("codex") });
    rt().block_on(h.step(&f, "t-asked-5", Role::Crew, &[], NOW)).unwrap();
    assert_eq!(f.calls(), vec!["configure t-asked-5 codex gpt-6.2-sol {\"effort\":\"low\"}"]);

    // An id T3 does not offer (or a disabled one) is said, not tried; the relay is never asked off Claude.
    let f = Fake::new(MAIN);
    f.run("r1", "completed");
    let mut h = harness(&f);
    ask_move("t-asked-3", to("cursor"));
    let out = rt().block_on(h.step(&f, "t-asked-3", Role::Crew, &[], NOW)).unwrap();
    assert!(matches!(&out[..], [Outcome::TellUser(l)] if l.contains("cursor") && l.contains("no enabled provider")), "{out:?}");
    assert!(f.instance() == MAIN && asked_move("t-asked-3").is_none());
    ask_move("t-asked-3r", to("codex"));
    let out = rt().block_on(h.step(&f, "t-asked-3r", Role::Relay, &[], NOW)).unwrap();
    assert!(matches!(&out[..], [Outcome::TellUser(_)]) && f.instance() == MAIN, "{out:?}");
}

/// Bug note 2026-12-15T23-06-43: moving a crewmate to Antigravity gemini-4-neon with effort="high" maps effort
/// to `thought_level`, rejects invalid levels cleanly, and notifies the port via `asked_move_failed` on failure.
#[test]
fn asked_move_maps_effort_to_thought_level_for_neon_and_reports_failures() {
    let caps = json!({"providers":[
        {"providerInstanceId":"codex","driverKind":"codex","runtimeModes":null,"constraints":[],
         "models":[{"id":"gpt-6.3-astra","options":[{"id":"reasoningEffort","values":["low","medium","high"],"default":"medium"}]}]},
        {"providerInstanceId":"antigravity","driverKind":"antigravity","runtimeModes":null,"constraints":[],
         "models":[{"id":"gemini-4-neon","options":[{"id":"thought_level","type":"select","options":[{"id":"low"},{"id":"medium"},{"id":"high","isDefault":true},{"id":"xhigh"}]}]}]},
    ]});
    let providers = providers_of(&caps);
    let neon = providers.iter().find(|p| p.instance == "antigravity").unwrap();
    assert!(neon.model_options.contains_key("gemini-4-neon"));

    let mut f = Fake::new("codex");
    f.providers = providers.clone();
    f.view.lock().unwrap().model = "gpt-6.3-astra".into();
    f.run("r1", "completed");
    let mut h = harness(&f);
    ask_move("t-neon-ok", Asked { instance: "antigravity".into(), model: Some("gemini-4-neon".into()), effort: Some("high".into()), at_ms: NOW });
    let out = rt().block_on(h.step(&f, "t-neon-ok", Role::Crew, &[], NOW)).unwrap();
    assert_eq!(out, vec![Outcome::Switched {
        from: Selection { instance: "codex".into(), model: "gpt-6.3-astra".into() },
        to: Selection { instance: "antigravity".into(), model: "gemini-4-neon".into() },
    }]);
    assert_eq!(f.calls(), vec!["configure t-neon-ok antigravity gemini-4-neon {\"thought_level\":\"high\"}"]);
    assert!(asked_move("t-neon-ok").is_none());

    // Invalid option value: settled, reported via asked_move_failed and TellToby, configure never called.
    let mut f = Fake::new("codex");
    f.providers = providers.clone();
    f.view.lock().unwrap().model = "gpt-6.3-astra".into();
    f.run("r1", "completed");
    let mut h = harness(&f);
    ask_move("t-neon-bad", Asked { instance: "antigravity".into(), model: Some("gemini-4-neon".into()), effort: Some("ultrathink".into()), at_ms: NOW });
    let out = rt().block_on(h.step(&f, "t-neon-bad", Role::Crew, &[], NOW)).unwrap();
    assert!(matches!(&out[..], [Outcome::TellUser(l)] if l.contains("thought_level takes one of")), "{out:?}");
    assert!(f.calls().iter().any(|c| c.starts_with("asked_move_failed t-neon-bad antigravity:") && c.contains("OPTION_INVALID")), "{:?}", f.calls());
    assert!(!f.calls().iter().any(|c| c.starts_with("configure ")), "{:?}", f.calls());
    assert!(asked_move("t-neon-bad").is_none());

    // T3 rejecting configure: settled and reported via asked_move_failed (never stuck in moving to Antigravity).
    let mut f = Fake::new("codex");
    f.providers = providers;
    f.view.lock().unwrap().model = "gpt-6.3-astra".into();
    f.run("r1", "completed");
    f.fail.lock().unwrap().push("configure");
    let mut h = harness(&f);
    ask_move("t-neon-err", Asked { instance: "antigravity".into(), model: Some("gemini-4-neon".into()), effort: Some("high".into()), at_ms: NOW });
    let out = rt().block_on(h.step(&f, "t-neon-err", Role::Crew, &[], NOW)).unwrap();
    assert!(matches!(&out[..], [Outcome::TellUser(l)] if l.contains("Antigravity") && l.contains("transport failed")), "{out:?}");
    assert!(f.calls().iter().any(|c| c.starts_with("asked_move_failed t-neon-err antigravity:") && c.contains("transport failed")), "{:?}", f.calls());
    assert!(asked_move("t-neon-err").is_none());
}

// ---- night1126 crew-switchover (bug note 2026-11-24T08-09-51) ----

/// 24 Nov 08:00: claude_code_2 hit its weekly limit. The relay moved, but every crewmate on that account waited for its
/// own turn to fail there first. An account at its limit is left by everyone on it: the thread that failed first
/// moves, and every other crewmate and task there is asked to follow (`Port::evacuate`), journaled once.
#[test]
fn an_account_at_its_limit_is_left_by_everyone_on_it() {
    rt().block_on(async {
        let f = Fake::new(TWO);
        let mut h = harness(&f);
        f.fail("r1", "Claude usage limit reached. This turn is paused until the 7-day limit resets in 73h 1m.");
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { to, .. }] if to.instance == MAIN), "{out:?}");
        assert!(f.calls().contains(&format!("evacuate {TWO} {MAIN}")), "{:?}", f.calls());
        let follow = h.journal.records().into_iter().find(|r| r["type"] == "harness follow").expect("journaled");
        assert_eq!((follow["from"].as_str(), follow["to"].as_str()), (Some(TWO), Some(MAIN)));
        assert!(follow["why"].as_str().unwrap().contains("weekly limit") || follow["why"].as_str().unwrap().contains("7-day"), "{follow}");
    });
    // A crewmate that hit the limit first takes the others along too.
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "You've hit your weekly limit · resets in 30h");
        h.step(&f, "t-crew", Role::Crew, &[], NOW).await.unwrap();
        assert!(f.calls().contains(&format!("evacuate {MAIN} {TWO}")), "{:?}", f.calls());
    });
    // A plain failure moves nobody else.
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = harness(&f);
        f.fail("r1", "Process exited with code 1");
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        f.fail("r2", "Process exited with code 1");
        h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap();
        assert!(!f.calls().iter().any(|c| c.starts_with("evacuate")), "{:?}", f.calls());
    });
}

/// 24 Nov 08:08: crew_change account asked EU4 to move; T3 refused once ("still running background agents or
/// commands") and the ask was dropped with a "could not move" line to Toby. T3's refusal for live work is a wait: the
/// ask stays (crew_status shows it), journaled once, and the move goes through on a later step.
#[test]
fn a_move_t3_refuses_for_background_work_waits_and_keeps_the_ask() {
    let to = Asked { instance: MAIN.into(), model: None, effort: None, at_ms: NOW };
    let f = Fake::new(TWO);
    f.run("r1", "completed");
    let mut h = harness(&f);
    ask_move("t-busy", to.clone());
    f.fail.lock().unwrap().push("configure-busy");
    assert_eq!(rt().block_on(h.step(&f, "t-busy", Role::Crew, &[], NOW)).unwrap(), vec![], "nothing said to Toby");
    assert_eq!(f.instance(), TWO);
    assert_eq!(asked_move("t-busy"), Some(to.clone()), "the ask still waits");
    assert_eq!(h.journal.records().iter().filter(|r| r["type"] == "harness deferred").count(), 1);
    let out = rt().block_on(h.step(&f, "t-busy", Role::Crew, &[], NOW + MIN)).unwrap();
    assert!(matches!(&out[..], [Outcome::Switched { to, .. }] if to.instance == MAIN), "{out:?}");
    assert!(asked_move("t-busy").is_none());
}

// ---- bug note 2026-11-29T07-16-27: the relay's outage is the user's choice ----

const EXPIRED: &str = "Claude could not authenticate. For subscription login, run `claude auth login` and sign in again.";
fn asking(f: &Fake) -> Harness { let mut h = harness(f); h.ask_relay(); h }
fn pick(thread: &str, instance: &str, at_ms: u64) { ask_move(thread, Asked { instance: instance.into(), model: None, effort: None, at_ms }); }

#[test]
fn what_takes_an_account_down_is_told_apart() {
    use crate::text::{auth_failure, down, Down};
    assert!(auth_failure(EXPIRED).is_some());
    for (text, want) in [
        (EXPIRED, Down::SignIn),
        ("Failed to authenticate: this login reached its time limit and cannot be renewed. Run `claude auth login` to sign in again", Down::SignIn),
        ("Your access token could not be refreshed because your refresh token was revoked. Please log out and sign in again.", Down::SignIn),
        ("Your Claude subscription has ended. Renew it to continue.", Down::Ended),
        ("Your organization does not have access to Claude. Please login again or contact your administrator.", Down::Ended),
        ("You've hit your weekly limit · resets Nov 30 at 1pm", Down::Quota),
        ("Claude Code process exited with code 127 before it started", Down::CannotStart),
        ("run failed: Provider session failed to open: Failed to open antigravity provider session provider-session:provider-instance:antigravity:thread:mcp%3Aexample:fixture", Down::CannotStart),
        ("API Error: 529 overloaded", Down::Failing),
        ("Process exited with code 1", Down::Failing),
    ] { assert_eq!(down(text), want, "{text}"); }
    // Another tool's line in a completed run is not the account's.
    let v = ThreadView { instance: TWO.into(), run: Some("r".into()), state: "completed".into(), error: Some(EXPIRED.into()), ..Default::default() };
    assert!(!failed_run(&v, NOW));
}

/// This morning's `harness/state.json`: moved off main until Monday, told "nothing is left" until then. A different
/// account fails: every instance is considered, and nothing is silenced.
#[test]
fn an_old_state_bars_and_silences_nothing() {
    rt().block_on(async {
        let monday = NOW + 30 * 60 * MIN;
        let old = |f: &Fake| {
            std::fs::create_dir_all(f.data.path().join("harness")).unwrap();
            std::fs::write(f.data.path().join("harness/state.json"), json!({"spent": {MAIN: monday}, "t3_down_told": false,
                "threads": {"t-old": {"last_move_until": monday, "handled_run": "r0", "retried_run": "r0", "failed_check": {}, "pending": null, "told_none_until": monday,
                    "wait": {"run": "r0", "until": monday}}}}).to_string()).unwrap();
        };
        // The engine alone (no app to ask): on to Codex, never back to main.
        let f = Fake::new(TWO);
        old(&f);
        let mut h = harness(&f);
        assert_eq!(h.state.threads["t-old"].told_none_until, Some(monday), "the old file was read");
        f.fail("r1", EXPIRED);
        h.step(&f, "t-old", Role::Relay, &[], NOW).await.unwrap();
        assert_eq!(f.instance(), "codex");
        // Nothing else there: said, though the old state had it told until Monday; once for this account.
        let mut f = Fake::new(TWO);
        f.providers.retain(|p| is_claude(&p.instance));
        old(&f);
        let mut h = harness(&f);
        f.fail("r1", EXPIRED);
        assert!(matches!(&h.step(&f, "t-old", Role::Relay, &[], NOW).await.unwrap()[..], [Outcome::TellUser(_)]));
        f.fail("r2", EXPIRED);
        assert_eq!(h.step(&f, "t-old", Role::Relay, &[], NOW + MIN).await.unwrap(), vec![]);
        // With the app asking: down within the one failed turn, no turn wasted there.
        let f = Fake::new(TWO);
        old(&f);
        let mut h = asking(&f);
        f.fail("r1", EXPIRED);
        assert_eq!(h.step(&f, "t-old", Role::Relay, &[], NOW).await.unwrap(), vec![]);
        let d = h.relay_down("t-old").unwrap();
        assert_eq!((d.kind, d.from.instance.as_str(), d.busy), (crate::text::Down::SignIn, TWO, false));
        assert!(f.calls().is_empty(), "nothing sent, nothing moved: {:?}", f.calls());
    });
}

#[test]
fn a_certain_failure_is_an_outage_at_once_and_any_other_after_ten_minutes_of_retries() {
    rt().block_on(async {
        for text in [EXPIRED, "Your Claude subscription has ended.", "You've hit your weekly limit · resets in 30h", "Claude Code process exited with code 127 before it started"] {
            let f = Fake::new(MAIN);
            let mut h = asking(&f);
            f.fail("r1", text);
            h.step(&f, "t-once", Role::Relay, &[], NOW).await.unwrap();
            assert!(h.relay_down("t-once").is_some() && f.calls().is_empty(), "{text}");
        }
        let f = Fake::new(MAIN);
        let mut h = asking(&f);
        // Retried in place, never an outage, for ten minutes.
        keep_failing(&f, &mut h, "t-once", "API Error: 529 overloaded", NOW, "r2").await;
        let first = h.relay_down("t-once").unwrap();
        let retries = f.sent.lock().unwrap().len();
        // He speaks again hours later, over a restart, and that fails too: the same outage, its newest run.
        let mut h = asking(&f);
        f.fail("r3", "API Error: 529 overloaded");
        h.step(&f, "t-once", Role::Relay, &[], NOW + 120 * MIN).await.unwrap();
        let again = h.relay_down("t-once").unwrap();
        assert_eq!((again.at_ms, again.run.as_str()), (first.at_ms, "r3"));
        assert_eq!(f.sent.lock().unwrap().len(), retries, "no retry into the open outage");
    });
}

/// A pick of Codex is bound, resumed and checked as any move; one that fails its check goes back to the card with no
/// turn spent on another account, and the next pick is made from there.
#[test]
fn a_pick_moves_the_relay_and_a_failed_one_goes_back_to_the_card() {
    rt().block_on(async {
        let f = Fake::new(TWO);
        let mut h = asking(&f);
        f.fail("r1", EXPIRED);
        h.step(&f, "t-pick", Role::Relay, &[], NOW).await.unwrap();
        pick("t-pick", "codex", NOW + 1);
        assert!(h.relay_down("t-pick").unwrap().busy);
        let out = h.step(&f, "t-pick", Role::Relay, &[], NOW + 1).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { to, .. }] if to.instance == "codex"), "{out:?}");
        assert!(f.last_sent().contains("bind_session") && f.last_sent().contains("islands_list"), "{}", f.last_sent());
        assert!(h.relay_down("t-pick").unwrap().busy, "down until its check passes");
        // Codex's run fails: back to the card; nothing else is tried.
        f.fail("sent-run-1", "Error: 401 Unauthorized");
        assert_eq!(h.step(&f, "t-pick", Role::Relay, &[], NOW + MIN).await.unwrap(), vec![]);
        let d = h.relay_down("t-pick").unwrap();
        assert!(d.failed.contains_key("codex") && !d.busy && d.at_ms == NOW && d.from.instance == TWO, "{d:?}");
        let sent = f.sent.lock().unwrap().len();
        assert_eq!(h.step(&f, "t-pick", Role::Relay, &[], NOW + 2 * MIN).await.unwrap(), vec![]);
        assert_eq!((f.sent.lock().unwrap().len(), h.relay_down("t-pick").unwrap().at_ms), (sent, NOW), "its failed run is no new outage");
        // Grok: its tool call answers, and the outage is over.
        pick("t-pick", "grok", NOW + 3 * MIN);
        h.step(&f, "t-pick", Role::Relay, &[], NOW + 3 * MIN).await.unwrap();
        assert_eq!(f.instance(), "grok");
        f.answer("t-pick", NOW + 4 * MIN, "grok-cli");
        let out = h.step(&f, "t-pick", Role::Relay, &[], NOW + 4 * MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Verified { .. }]), "{out:?}");
        assert!(h.relay_down("t-pick").is_none());
    });
}

#[test]
fn signed_in_again_resumes_in_place_and_his_own_working_turn_ends_the_outage() {
    rt().block_on(async {
        let f = Fake::new(TWO);
        let mut h = asking(&f);
        f.fail("r1", EXPIRED);
        h.step(&f, "t-in", Role::Relay, &[], NOW).await.unwrap();
        pick("t-in", TWO, NOW + MIN);
        assert_eq!(h.step(&f, "t-in", Role::Relay, &[], NOW + MIN).await.unwrap(), vec![Outcome::Retried]);
        assert!(h.relay_down("t-in").is_none() && f.instance() == TWO);
        assert_eq!(f.calls(), ["send t-in"], "no move");
        assert_eq!(h.take_started().last().unwrap().after.as_deref(), Some("r1"), "it continues the failed run");
        // This morning at 07:00: he signed in himself and went on in T3 while a move was still asked for.
        f.fail("r2", EXPIRED);
        h.step(&f, "t-in", Role::Relay, &[], NOW + 2 * MIN).await.unwrap();
        f.run("r3", "running");
        pick("t-in", "codex", NOW + 3 * MIN);
        h.step(&f, "t-in", Role::Relay, &[], NOW + 3 * MIN).await.unwrap();
        assert_eq!(f.instance(), TWO, "never over his working turn");
        f.run("r3", "completed");
        h.step(&f, "t-in", Role::Relay, &[], NOW + 4 * MIN).await.unwrap();
        assert!(h.relay_down("t-in").is_none() && asked_move("t-in").is_none() && f.instance() == TWO);
    });
}

/// Review 29 Nov, 10: a completed run failed only when its last reply is, whole, the account's own sign-in error.
#[test]
fn a_run_that_quotes_or_discusses_the_sign_in_error_did_not_fail() {
    const OWN: &str = "Failed to authenticate: this login reached its time limit and cannot be renewed. Run `claude auth login` to sign in again, or use `claude setup-token` and set CLAUDE_CODE_OAUTH_TOKEN for unattended jobs";
    let state = |texts: &[&str]| {
        let items: Vec<Value> = texts.iter().map(|t| json!({"type":"assistant_message","runId":"r1","text":t})).collect();
        view_of(&json!({"thread":{"status":"completed","latestRunId":"r1","providerInstanceId":TWO},"recentRuns":[{"runId":"r1","status":"completed"}],"items":items})).state
    };
    assert_eq!(state(&["Checking.", OWN]), "failed");
    assert_eq!(state(&["Failed to authenticate. API Error: 401 {\"type\":\"error\"}"]), "failed");
    let discussed = format!("{OWN}. That was the error at 05:20; the fix is in.");
    for texts in [&[OWN, "It works again."][..], &[discussed.as_str()], &["Claude could not authenticate. That is T3's wording of it."],
        &["The log says \"Failed to authenticate: OAuth session expired and could not be refreshed\"."], &["The error:\nFailed to authenticate: OAuth token revoked"]] {
        assert_eq!(state(texts), "completed", "{texts:?}");
    }
}

/// Re-check 29 Nov: the two sign-in texts an earlier fix missed, as the reply of a completed run and of a failed one,
/// are the account's sign-in failure (no retry is spent on them).
#[test]
fn a_sign_in_error_given_as_the_reply_is_a_sign_in_failure_in_a_completed_or_failed_run() {
    for text in ["Claude could not authenticate. For subscription login, run `claude auth login` on this environment's machine from \"/Users/me/Library/Application Support/Heimdall T3/background-t3\", with CLAUDE_CONFIG_DIR set to \"/Users/me/.claude-account2\", then start a new thread. For API-key authentication, check this instance's configured credentials.",
        "Failed to authenticate. API Error: 401 Invalid authentication credentials"] {
        for status in ["completed", "failed"] {
            let v = view_of(&json!({"thread":{"status":status,"latestRunId":"r1","providerInstanceId":TWO},"recentRuns":[{"runId":"r1","status":status}],
                "items":[{"type":"assistant_message","runId":"r1","text":text}]}));
            assert!(matches!(classify(&v, NOW), Some(Trouble::Failed { text, .. }) if crate::text::auth_failure(&text).is_some()), "{status}: {text}");
        }
    }
}

/// Review 29 Nov, 2: an asked move says what holds it, also a thread that waits; only "Move anyway" ends live work, a
/// failed check waits for none, and resuming in place ends none.
#[test]
fn a_held_pick_says_why_and_only_move_anyway_ends_the_work() {
    rt().block_on(async {
        let f = Fake::new(TWO);
        let mut h = asking(&f);
        f.fail("r1", EXPIRED);
        h.step(&f, "t-held", Role::Relay, &[], NOW).await.unwrap();
        *f.work.lock().unwrap() = Some("a sub-agent".into());
        pick("t-held", "codex", NOW + 1);
        h.step(&f, "t-held", Role::Relay, &[], NOW + 1).await.unwrap();
        assert_eq!(h.relay_down("t-held").unwrap().blocked.as_deref(), Some("a sub-agent"));
        f.run("r2", "waiting");
        h.step(&f, "t-held", Role::Relay, &[], NOW + 2).await.unwrap();
        assert_eq!(h.relay_down("t-held").unwrap().blocked.as_deref(), Some("its T3 thread waits for an answer"));
        assert!(f.instance() == TWO && f.calls().is_empty(), "nothing is ended by itself: {:?}", f.calls());
        // Forced for another ask: not this one's word.
        force_move("t-held", NOW);
        h.step(&f, "t-held", Role::Relay, &[], NOW + 3).await.unwrap();
        assert_eq!(f.instance(), TWO);
        force_move("t-held", NOW + 1);
        h.step(&f, "t-held", Role::Relay, &[], NOW + 4).await.unwrap();
        assert_eq!((f.instance().as_str(), f.calls()[0].as_str()), ("codex", "stop"));
        assert_eq!(h.relay_down("t-held").unwrap().blocked, None);
        // Its check fails while work still runs there: back to the card at once.
        h.step(&f, "t-held", Role::Relay, &[], NOW + 4 + CHECK_MS).await.unwrap();
        assert!(h.relay_down("t-held").unwrap().failed.contains_key("codex"));

        let f = Fake::new(TWO);
        let mut h = asking(&f);
        f.fail("r1", EXPIRED);
        h.step(&f, "t-place", Role::Relay, &[], NOW).await.unwrap();
        *f.work.lock().unwrap() = Some("a sub-agent".into());
        pick("t-place", TWO, NOW + 1);
        assert_eq!(h.step(&f, "t-place", Role::Relay, &[], NOW + 1).await.unwrap(), vec![Outcome::Retried]);
        assert!(!f.calls().iter().any(|c| c == "stop"));
    });
}

/// Review 29 Nov, 5: neither a pick nor its one tool call clears what the engine saw of an account.
#[test]
fn a_pick_keeps_what_the_engine_saw_of_the_account() {
    rt().block_on(async {
        let f = Fake::new(MAIN);
        let mut h = asking(&f);
        h.state.spent.insert(TWO.into(), NOW + 60 * MIN);
        f.fail("r1", "You've hit your weekly limit · resets in 30h");
        h.step(&f, "t-keep", Role::Relay, &[], NOW).await.unwrap();
        assert_eq!(h.relay_down("t-keep").unwrap().limits, BTreeMap::from([(MAIN.to_owned(), NOW + 30 * 60 * MIN)]));
        pick("t-keep", TWO, NOW + 1);
        h.step(&f, "t-keep", Role::Relay, &[], NOW + 1).await.unwrap();
        f.answer("t-keep", NOW + 2, "claude-code");
        h.step(&f, "t-keep", Role::Relay, &[], NOW + 2).await.unwrap();
        assert!(h.relay_down("t-keep").is_none() && h.state.spent.contains_key(TWO) && h.state.limits.contains_key(MAIN));
    });
}

/// He moved the relay in the Agent menu and its new turn is long: Heimdall's tools called from there end the outage.
#[test]
fn a_long_working_turn_that_called_heimdalls_tools_ends_the_outage() {
    rt().block_on(async {
        let f = Fake::new(TWO);
        let mut h = asking(&f);
        f.fail("r1", EXPIRED);
        h.step(&f, "t-long", Role::Relay, &[], NOW).await.unwrap();
        f.view.lock().unwrap().instance = MAIN.into();
        f.run("r2", "running");
        h.step(&f, "t-long", Role::Relay, &[], NOW + MIN).await.unwrap();
        assert!(h.relay_down("t-long").unwrap().busy, "nothing shows it works yet");
        f.answer("t-long", NOW + 2 * MIN, "claude-code");
        h.step(&f, "t-long", Role::Relay, &[], NOW + 2 * MIN).await.unwrap();
        assert!(h.relay_down("t-long").is_none());
    });
}

// ---- night1130 relay-switch (bug notes 2026-11-30T07-24-00, 2026-11-30T07-36-39) ----

const PAST_DUE: &str = "Claude Code can't use your Claude subscription, usually because a payment is past due. Update your billing at claude.ai/settings/billing";

/// 30 Nov 06:44: the payment past due was read as a passing glitch and the dead account was tried again for 24 s. It is
/// an outage at once, named by its real reason, with no turn spent there.
#[test]
fn a_payment_past_due_is_an_outage_at_once_with_no_retry() {
    use crate::text::{down, Down};
    assert_eq!(down(PAST_DUE), Down::Billing);
    assert!(Down::Billing.gone() && Down::SignIn.gone() && Down::Quota.gone() && Down::Ended.gone() && !Down::Failing.gone() && !Down::CannotStart.gone());
    rt().block_on(async {
        let f = Fake::new(TWO);
        let mut h = asking(&f);
        f.fail("r1", PAST_DUE);
        assert_eq!(h.step(&f, "t-bill", Role::Relay, &[], NOW).await.unwrap(), vec![]);
        let d = h.relay_down("t-bill").expect("down at once");
        assert_eq!(d.kind, Down::Billing);
        assert!(d.why.contains("payment is past due"), "{}", d.why);
        assert!(f.calls().is_empty(), "no retry on the dead account: {:?}", f.calls());
        // The engine alone (no app to ask) does not retry it either: it moves on at once.
        let f = Fake::new(TWO);
        let mut h = harness(&f);
        f.fail("r1", PAST_DUE);
        let out = h.step(&f, "t-bill2", Role::Relay, &[], NOW).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { .. }, ..]), "{out:?}");
        assert!(!f.sent.lock().unwrap().iter().any(|m| m.starts_with("Your last run failed.")), "no retry");
    });
}

/// 30 Nov 06:51 and 06:52: a card pick's move waited for its check; his menu pick moved the relay and worked, and at
/// 06:56:34 the older check timed out ("Antigravity didn't take over"). A move he made by hand supersedes it.
#[test]
fn a_move_he_made_by_hand_supersedes_the_check_still_waiting() {
    rt().block_on(async {
        let f = Fake::new(TWO);
        let mut h = asking(&f);
        f.fail("r1", EXPIRED);
        h.step(&f, "t-hand", Role::Relay, &[], NOW).await.unwrap();
        pick("t-hand", "antigravity", NOW + MIN);
        let mut f = f;
        f.providers.push(provider("antigravity", &["gemini-4-neon"], true));
        let out = h.step(&f, "t-hand", Role::Relay, &[], NOW + MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { .. }]), "{out:?}");
        // His menu move, a minute later; its run is long.
        moved_by_hand("t-hand", NOW + 2 * MIN);
        f.run("r-menu", "running");
        let out = h.step(&f, "t-hand", Role::Relay, &[], NOW + 2 * MIN + CHECK_MS).await.unwrap();
        assert_eq!(out, vec![], "no timeout of the superseded move");
        let d = h.relay_down("t-hand").unwrap();
        assert!(!d.failed.contains_key("antigravity"), "nothing failed: {d:?}");
        assert!(h.journal.records().iter().any(|r| r["type"] == "harness check superseded"));
        // Its run ends well: the outage is over.
        f.run("r-menu", "completed");
        h.step(&f, "t-hand", Role::Relay, &[], NOW + 3 * MIN + CHECK_MS).await.unwrap();
        assert!(h.relay_down("t-hand").is_none());
    });
}

/// 30 Nov 06:54:16: Antigravity checked in through Heimdall's CLI from the relay's thread, and the move's check never
/// saw it. Either route counts now, and the words that start a move send it to its MCP tools first.
#[test]
fn a_check_in_through_the_cli_counts_and_the_move_asks_for_it_first() {
    let cli = |at: u64| Client { name: heimdall_emergency::mcp::CLI_CLIENT.into(), version: "cli".into(), session_ms: Some(at) };
    assert!(answers_for(&cli(NOW + 1), "antigravity", NOW) && answers_for(&cli(NOW + 1), MAIN, NOW));
    assert!(!answers_for(&cli(NOW - 1), "antigravity", NOW), "a call from before the move proves nothing");
    let m = resume_message(Role::Relay, "its payment is past due", TWO, "antigravity", Some("hb-x"));
    assert!(m.contains(CHECK_IN_FIRST.trim()) && m.contains("as an MCP tool") && m.contains("islands_list"), "{m}");
    assert!(m.find("Before any other tool").unwrap() < m.find("bind_session").unwrap());
    assert!(!m.contains("through his CLI it answers at once"), "no nudge toward the CLI: {m}");
    rt().block_on(async {
        let mut f = Fake::new(TWO);
        f.providers.push(provider("antigravity", &["gemini-4-neon"], true));
        let mut h = asking(&f);
        f.fail("r1", PAST_DUE);
        h.step(&f, "t-cli", Role::Relay, &[], NOW).await.unwrap();
        pick("t-cli", "antigravity", NOW + MIN);
        h.step(&f, "t-cli", Role::Relay, &[], NOW + MIN).await.unwrap();
        *f.answered.lock().unwrap() = Some(("t-cli".into(), NOW + 2 * MIN, cli(NOW + 2 * MIN)));
        let out = h.step(&f, "t-cli", Role::Relay, &[], NOW + 2 * MIN).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Verified { .. }]), "{out:?}");
        assert!(h.relay_down("t-cli").is_none());
    });
}

/// Toby, 30 Nov 07:33: Claude Code's accounts and models are one app; Codex, Grok and Antigravity are each another.
#[test]
fn claude_accounts_are_one_app_and_every_other_harness_its_own() {
    assert!(same_app(MAIN, TWO) && same_app("codex", "codex_work"));
    assert!(!same_app(TWO, "antigravity") && !same_app("codex", "grok") && !same_app(MAIN, "codex"));
}
// ---- end night1130 relay-switch ----

// ---- night1130 accounts-routing ----
/// Toby, 30 Nov 10:05 and 12:02: the crew moves only to accounts he allowed, never to one seen dead on the list.
#[test]
fn the_crew_moves_only_to_allowed_accounts_that_answer() {
    agent::accounts::isolate_this_thread();
    let p = all_providers();
    let none = BTreeMap::new();
    agent::accounts::set_allowed(Some(vec![MAIN.into(), "codex".into()]));
    assert_eq!(targets(MAIN, &p, &[], &none, &none, NOW), ["codex"]);
    agent::accounts::set_allowed(None);
    agent::accounts::mark_gone(TWO, agent::accounts::GoneReason::Billing, "Claude Code can't use your Claude subscription", None, NOW);
    assert_eq!(targets(MAIN, &p, &[], &none, &none, NOW), ["codex", "grok"]);
    assert_eq!(targets(MAIN, &p, &[], &none, &none, NOW + agent::accounts::GONE_RECHECK_MS), [TWO, "codex", "grok"], "tried again later");
}
// ---- end night1130 accounts-routing ----

// ---- night1130 review 1130 #3 ----
/// Review 1130 #3: the relay failing on a lapsed payment marks its account for every account choice, told once however
/// often it fails there; the engine moving it on its own takes everyone on that account along, as for a usage limit.
#[test]
fn a_relay_billing_failure_marks_the_account_once_and_everyone_on_it_follows() {
    let told = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
    let t = told.clone();
    rt().block_on(async {
        // After the fake: it isolates this thread's accounts (night1201 network).
        let f = Fake::new(TWO);
        agent::accounts::set_gone_listener(std::sync::Arc::new(move |i, g| t.lock().unwrap().push(format!("{i}: {}", g.reason.said()))));
        let mut h = asking(&f);
        f.fail("r1", PAST_DUE);
        h.step(&f, "t-b", Role::Relay, &[], NOW).await.unwrap();
        assert_eq!(agent::accounts::gone(TWO, NOW).map(|g| g.reason), Some(agent::accounts::GoneReason::Billing));
        f.fail("r2", PAST_DUE);
        h.step(&f, "t-b", Role::Relay, &[], NOW + MIN).await.unwrap();
        assert_eq!(told.lock().unwrap().clone(), [format!("{TWO}: its payment is past due")], "one report");
        // The engine alone moves the relay: the crew and tasks on that account follow.
        let f = Fake::new(TWO);
        let mut h = harness(&f);
        f.fail("r1", PAST_DUE);
        let out = h.step(&f, "t-e", Role::Relay, &[], NOW).await.unwrap();
        assert!(matches!(&out[..], [Outcome::Switched { .. }, ..]), "{out:?}");
        assert!(f.calls().iter().any(|c| c.starts_with(&format!("evacuate {TWO} "))), "{:?}", f.calls());
    });
}

/// Review 1130 #3: a hop of the relay to another app (a new relay thread, which the engine never moves) off an account
/// that cannot serve anyone asks everyone on it to follow: to a live allowed account of that app when there is one, else
/// to where the relay went. A failure that may pass by itself, or a sign-in not seen dead, moves nobody.
#[test]
fn a_hop_off_a_dead_account_takes_everyone_on_it_along() {
    agent::accounts::isolate_this_thread();
    let down = |kind: crate::text::Down, dead: bool| RelayDown { at_ms: NOW, run: "r1".into(), from: Selection { instance: TWO.into(), model: "claude-opus-5-5".into() }, kind, why: "its payment is past due".into(),
        until_ms: None, failed: BTreeMap::new(), busy: false, blocked: None, limits: BTreeMap::new(), dead };
    let _ = take_follows();
    assert!(!follow_after_hop(&down(crate::text::Down::Failing, false), "antigravity"));
    assert!(!follow_after_hop(&down(crate::text::Down::SignIn, false), "antigravity"), "a sign-in not seen dead may come back");
    assert!(follow_after_hop(&down(crate::text::Down::Billing, false), "antigravity"));
    assert!(follow_after_hop(&down(crate::text::Down::SignIn, true), "antigravity"));
    assert_eq!(take_follows().len(), 2);
    rt().block_on(async {
        let f = Fake::new("antigravity");
        let mut h = harness(&f);
        let moved = h.follow(&f, TWO, "antigravity", "its payment is past due", &[], NOW).await.unwrap();
        assert_eq!(moved, ["crewmate Hub (t-hub)"]);
        assert_eq!(f.calls().last().unwrap(), &format!("evacuate {TWO} {MAIN}"), "the main account: the same app, no new thread");
        agent::accounts::set_allowed(Some(vec![TWO.into(), "codex".into(), "antigravity".into()]));
        h.follow(&f, TWO, "antigravity", "its payment is past due", &[], NOW).await.unwrap();
        assert_eq!(f.calls().last().unwrap(), &format!("evacuate {TWO} antigravity"), "none left in that app: where the relay went");
    });
}
// ---- end night1130 review 1130 #3 ----


// ---- night1201 network (bug note 2026-11-30T16-06-00) ----
/// Claude Code's own words on 30 Nov 15:50.
const DROP: &str = "API Error: Can't reach the API server (ENOTFOUND)";
/// An account no other test marks, so the process-wide dead-account list says only what this test did.
const NET_ACCOUNT: &str = "claudeAgent_night1201";

/// 15:50-16:02: every relay run failed on ENOTFOUND, and Heimdall sent "Your last run failed…" into the dead network,
/// checked every account and put up switch cards. Now a drop is its own class: the relay is held with no retry, no
/// outage (so no account check, card, switch or hop), no move and no account marked gone, until the host answers; then
/// the controller goes on in the same thread, and only a drop again right after that with the host answering is handled
/// as any failure.
#[test]
fn a_network_drop_holds_the_relay_with_no_retry_switch_or_hop_and_marks_no_account() {
    assert_eq!(crate::text::down(DROP), crate::text::Down::Network);
    assert!(!crate::text::Down::Network.gone());
    rt().block_on(async {
        let f = Fake::new(NET_ACCOUNT);
        let mut h = harness(&f);
        h.ask_relay();
        *f.net.lock().unwrap() = agent::net::Seen::Down(NOW - MIN);
        f.fail("r1", DROP);
        for at in [NOW, NOW + MIN, NOW + 5 * MIN] {
            let out = h.step(&f, "t-relay", Role::Relay, &[], at).await.unwrap();
            assert_eq!(out, vec![], "nothing said by the engine, no retry, no move");
        }
        assert_eq!(f.calls(), Vec::<String>::new(), "no send, configure, bind or stop while the network is down");
        assert_eq!(h.relay_down("t-relay"), None, "no outage: no account check, card, switch or hop");
        assert_eq!(f.instance(), NET_ACCOUNT, "the thread stays on its account");
        assert_eq!(h.net_hold("t-relay"), Some(NetHold { run: "r1".into(), since_ms: NOW - MIN, seen_ms: NOW, back_ms: None }));
        assert!(agent::accounts::gone(NET_ACCOUNT, NOW + 6 * MIN).is_none(), "no account marked gone");
        // The host answers: the hold says so at the next step (the watcher wakes it), still nothing sent by the engine:
        // the controller holds the words and puts them in.
        *f.net.lock().unwrap() = agent::net::Seen::Up;
        h.step(&f, "t-relay", Role::Relay, &[], NOW + 12 * MIN).await.unwrap();
        assert_eq!(h.net_hold("t-relay").and_then(|n| n.back_ms), Some(NOW + 12 * MIN));
        assert_eq!(f.calls(), Vec::<String>::new());
        // The controller went on in the same thread: the hold is over.
        network_resumed("t-relay", NOW + 12 * MIN);
        f.run("r2", "running");
        h.step(&f, "t-relay", Role::Relay, &[], NOW + 12 * MIN + 1).await.unwrap();
        assert_eq!(h.net_hold("t-relay"), None);
        // That run fails on a drop again at once while the host answers: not the network, so the usual path (continued
        // once where it is).
        f.fail("r2", DROP);
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + 13 * MIN).await.unwrap();
        assert_eq!(out, vec![Outcome::Retried], "{:?}", f.calls());
        assert!(f.last_sent().starts_with("Your last run failed"));
        let kinds: Vec<String> = h.journal.records().iter().filter_map(|r| r["type"].as_str().map(str::to_owned)).collect();
        for k in ["harness network down", "harness network back", "harness network resumed", "harness network not the cause"] {
            assert!(kinds.iter().any(|x| x == k), "{k} in {kinds:?}");
        }
        assert!(agent::accounts::gone(NET_ACCOUNT, NOW + 14 * MIN).is_none(), "still no account marked gone");
    });
}

/// Review 1201 #3: "Request timed out." reads as a drop, but the reachability check finds the host answering. No hold:
/// nothing said of the network, no "The internet was down from X to Y" written into the thread; the run is handled as
/// any failure (continued once where it is).
#[test]
fn a_timeout_with_the_host_answering_is_an_ordinary_failure_not_a_network_hold() {
    rt().block_on(async {
        for text in ["Request timed out.", "socket hang up", "stream disconnected before completion", "fetch failed", "write EPIPE", "Connection error."] {
            let f = Fake::new(NET_ACCOUNT);
            let mut h = harness(&f);
            h.ask_relay();
            *f.net.lock().unwrap() = agent::net::Seen::Up;
            f.fail("r1", text);
            let out = h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
            assert_eq!(h.net_hold("t-relay"), None, "{text}: no hold while the host answers");
            assert_eq!(out, vec![Outcome::Retried], "{text}: {:?}", f.calls());
            assert!(f.last_sent().starts_with("Your last run failed"), "{text}: {}", f.last_sent());
            assert!(!f.last_sent().contains("internet was down"), "{text}");
        }
    });
}

/// While the watcher is still looking, nothing is decided; with no app to hold the words, the engine itself goes on
/// in the same thread once, with the drop's times, as soon as the host answers.
#[test]
fn without_the_app_the_engine_resumes_the_failed_run_once_when_the_network_is_back() {
    rt().block_on(async {
        let f = Fake::new(NET_ACCOUNT);
        let mut h = harness(&f);
        *f.net.lock().unwrap() = agent::net::Seen::Checking;
        f.fail("r1", "getaddrinfo ENOTFOUND api.anthropic.com");
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap(), vec![]);
        assert_eq!(h.net_hold("t-relay"), None, "not held before the watcher knows");
        *f.net.lock().unwrap() = agent::net::Seen::Down(NOW);
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW + 2_000).await.unwrap(), vec![]);
        assert_eq!(h.net_hold("t-relay").map(|n| n.seen_ms), Some(NOW), "seen when the failure was first seen");
        *f.net.lock().unwrap() = agent::net::Seen::Up;
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + 12 * MIN).await.unwrap();
        assert_eq!(out, vec![Outcome::Retried]);
        assert_eq!(f.calls(), vec!["send t-relay".to_owned()], "one message, into the same thread");
        assert!(f.last_sent().contains("The internet was down from") && f.last_sent().contains("continue"), "{}", f.last_sent());
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW + 12 * MIN + 1).await.unwrap(), vec![]);
        assert_eq!(f.calls().len(), 1, "resumed once");
        assert_eq!(h.take_started().len(), 1, "the run it started goes back to the controller");
    });
}

// ---- fix1203 net (bug notes 2026-12-03T18-42-21, 2026-12-03T13-16-21) ----
/// T3 Code's own words for Claude Code's failed retries on 3 Dec 17:27 and 17:37, with the Mac offline.
const API_UNKNOWN: &str = "Provider error: Claude API unknown.";
const UNKNOWN_ACCOUNT: &str = "claudeAgent_fix1203";

/// 17:27/17:37: "Provider error: Claude API unknown." opened an account outage ("it failed twice in a row") while the
/// Mac had no network; Heimdall then failed over Opus -> Sonnet -> Antigravity. Now it is network-suspect: the host is
/// probed first, and with the host down the relay is held: no retry into the dead network, no outage, no move, and no
/// account marked failed or gone.
#[test]
fn claude_api_unknown_with_the_host_down_is_a_network_hold_never_an_outage_or_a_failed_mark() {
    assert_eq!(crate::text::down(API_UNKNOWN), crate::text::Down::Network);
    rt().block_on(async {
        let f = Fake::new(UNKNOWN_ACCOUNT);
        let mut h = asking(&f);
        *f.net.lock().unwrap() = agent::net::Seen::Checking;
        f.fail("r1", API_UNKNOWN);
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap(), vec![], "nothing before the host is probed");
        *f.net.lock().unwrap() = agent::net::Seen::Down(NOW - MIN);
        for at in [NOW + 2_000, NOW + MIN, NOW + 20 * MIN] {
            assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], at).await.unwrap(), vec![]);
        }
        assert_eq!(f.calls(), Vec::<String>::new(), "no retry, configure or bind");
        assert_eq!(h.relay_down("t-relay"), None, "no outage");
        assert!(h.net_hold("t-relay").is_some_and(|n| n.run == "r1" && n.since_ms == NOW - MIN));
        assert!(!h.state.spent.contains_key(UNKNOWN_ACCOUNT), "no failed mark on the account: {:?}", h.state.spent);
        assert!(agent::accounts::gone(UNKNOWN_ACCOUNT, NOW + 21 * MIN).is_none());
    });
}

/// A failure that names no account reason ("Provider turn failed.") is probed for first, then continued in place in the
/// same thread on the same model: never an outage, never a move, however often it fails within ten minutes.
#[test]
fn an_unknown_failure_with_no_account_reason_is_probed_then_retried_in_place() {
    rt().block_on(async {
        let f = Fake::new(UNKNOWN_ACCOUNT);
        let mut h = asking(&f);
        *f.net.lock().unwrap() = agent::net::Seen::Checking;
        f.fail("r1", "Provider error: Provider turn failed.");
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap(), vec![], "the host is probed first");
        assert!(f.calls().is_empty());
        *f.net.lock().unwrap() = agent::net::Seen::Up;
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW + 1_000).await.unwrap(), vec![Outcome::Retried]);
        assert_eq!(f.calls(), ["send t-relay"], "continued in the same thread");
        for (i, at) in [NOW + MIN, NOW + 3 * MIN, NOW + 7 * MIN].into_iter().enumerate() {
            f.fail(&format!("r{}", i + 2), "Provider error: Antigravity stopped this turn because of an error.");
            assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], at).await.unwrap(), vec![Outcome::Retried], "{i}");
        }
        assert_eq!(f.instance(), UNKNOWN_ACCOUNT);
        assert_eq!(f.view.lock().unwrap().model, "claude-opus-5-5", "same model");
        assert!(h.relay_down("t-relay").is_none(), "no outage card");
        assert!(!f.calls().iter().any(|c| c.starts_with("configure") || c.starts_with("bind")), "{:?}", f.calls());
    });
}

/// 3 Dec 17:37:28 an outage opened (kind failing); 17:38:12 api.anthropic.com was confirmed down; the outage stayed an
/// account outage and its countdown switched the relay. Now an open outage of no account reason becomes the network
/// hold the moment the host is confirmed down: the outage ends, the account's failed mark goes, the run waits.
#[test]
fn an_open_outage_becomes_the_network_hold_once_the_host_is_confirmed_down() {
    rt().block_on(async {
        let f = Fake::new(UNKNOWN_ACCOUNT);
        let mut h = asking(&f);
        keep_failing(&f, &mut h, "t-relay", "API Error: 529 overloaded", NOW, "r2").await;
        let d = h.relay_down("t-relay").expect("ten minutes of failures with the host up: an outage");
        assert_eq!(d.kind, crate::text::Down::Failing);
        assert!(h.state.spent.contains_key(UNKNOWN_ACCOUNT));
        // The host goes down.
        *f.net.lock().unwrap() = agent::net::Seen::Down(NOW + FAILING_LIMIT_MS + MIN);
        h.step(&f, "t-relay", Role::Relay, &[], NOW + FAILING_LIMIT_MS + 2 * MIN).await.unwrap();
        assert_eq!(h.relay_down("t-relay"), None, "the outage is over");
        assert!(h.net_hold("t-relay").is_some_and(|n| n.run == "r2" && n.back_ms.is_none()));
        assert!(!h.state.spent.contains_key(UNKNOWN_ACCOUNT), "its failed mark is gone");
        assert!(h.journal.records().iter().any(|r| r["type"] == "harness outage became network hold"));
        // The host answers: the hold says so, and the controller goes on in the same thread.
        *f.net.lock().unwrap() = agent::net::Seen::Up;
        h.step(&f, "t-relay", Role::Relay, &[], NOW + FAILING_LIMIT_MS + 5 * MIN).await.unwrap();
        assert_eq!(h.net_hold("t-relay").and_then(|n| n.back_ms), Some(NOW + FAILING_LIMIT_MS + 5 * MIN));
        assert_eq!(f.instance(), UNKNOWN_ACCOUNT, "never moved");
        // A usage limit is an account's: never converted.
        let f = Fake::new(UNKNOWN_ACCOUNT);
        let mut h = asking(&f);
        f.fail("r1", "You've hit your weekly limit · resets in 30h");
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        *f.net.lock().unwrap() = agent::net::Seen::Down(NOW);
        h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap();
        assert!(h.relay_down("t-relay").is_some() && h.net_hold("t-relay").is_none());
    });
}

/// Review of fix1203 #1: each new failed run is first checked (`Seen::Checking`), then found up at the next pass. That
/// two-pass look must neither restart the streak nor shorten the backoff: the waits grow, and ten minutes of failures
/// with the host up still open the outage.
#[test]
fn checking_each_failure_first_keeps_the_backoff_and_the_ten_minute_limit() {
    rt().block_on(async {
        let f = Fake::new(UNKNOWN_ACCOUNT);
        let mut h = asking(&f);
        let mut retries = vec![];
        let mut at = NOW;
        for i in 0..40 {
            f.fail(&format!("r{i}"), API_UNKNOWN);
            *f.net.lock().unwrap() = agent::net::Seen::Checking;
            h.step(&f, "t-relay", Role::Relay, &[], at).await.unwrap();
            *f.net.lock().unwrap() = agent::net::Seen::Up;
            // The engine's passes until it acts on this run.
            loop {
                at += 15_000;
                let out = h.step(&f, "t-relay", Role::Relay, &[], at).await.unwrap();
                if out == vec![Outcome::Retried] { retries.push(at); break; }
                if h.relay_down("t-relay").is_some() { break; }
                *f.net.lock().unwrap() = agent::net::Seen::Checking;
                h.step(&f, "t-relay", Role::Relay, &[], at).await.unwrap();
                *f.net.lock().unwrap() = agent::net::Seen::Up;
            }
            if h.relay_down("t-relay").is_some() { break; }
        }
        let gaps: Vec<u64> = retries.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.windows(2).all(|g| g[1] >= g[0]) && gaps.last().is_some_and(|g| *g >= 2 * MIN), "the waits grow: {gaps:?}");
        assert!(retries.len() <= 7, "a backoff, not a retry every pass: {} retries", retries.len());
        let d = h.relay_down("t-relay").expect("the outage after ten minutes of failures with the host up");
        assert!(d.at_ms - NOW >= FAILING_LIMIT_MS && d.at_ms - NOW < FAILING_LIMIT_MS + 5 * MIN, "{}", d.at_ms - NOW);
        assert_eq!(f.instance(), UNKNOWN_ACCOUNT);
    });
}

// ---- fix1203 review ----
/// An account no other test marks.
const REVIEW_ACCOUNT: &str = "claudeAgent_fix1203_review";

/// Review of fix1203, finding 1: the streak's start was cleared only by a completed run or a network hold, and was kept
/// over restarts, so one transient failure long after an old streak opened the outage (or moved the relay) at once. A
/// streak now ends with any sign its provider worked, on another instance, or after a gap; a retry still running ends
/// nothing, so ten minutes of real failures still open the outage.
#[test]
fn a_stale_failure_streak_never_turns_one_new_failure_into_an_outage() {
    const ERR: &str = "API Error: 529 overloaded";
    let one_failure_is_retried = |h: &Harness, out: &[Outcome], what: &str| {
        assert_eq!(out, [Outcome::Retried], "{what}");
        assert!(h.relay_down("t-relay").is_none(), "{what}: no outage");
    };
    rt().block_on(async {
        // Its retry was interrupted; half an hour later one failure.
        let f = Fake::new(REVIEW_ACCOUNT);
        let mut h = asking(&f);
        f.fail("r1", ERR);
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        f.run("sent-run-1", "interrupted");
        h.step(&f, "t-relay", Role::Relay, &[], NOW + MIN).await.unwrap();
        f.fail("r2", ERR);
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + 30 * MIN).await.unwrap();
        one_failure_is_retried(&h, &out, "after an interrupted retry");

        // Agent off and on: the same thread, its saved streak an hour old.
        let f = Fake::new(REVIEW_ACCOUNT);
        let mut h = asking(&f);
        f.fail("r1", ERR);
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        let mut h = asking(&f);
        f.fail("r2", ERR);
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + 60 * MIN).await.unwrap();
        one_failure_is_retried(&h, &out, "an hour later, over a restart");

        // A state saved before the streak knew its instance and last failure counts as stale.
        let f = Fake::new(REVIEW_ACCOUNT);
        std::fs::create_dir_all(f.data.path().join("harness")).unwrap();
        std::fs::write(f.data.path().join("harness/state.json"), json!({"spent": {}, "t3_down_told": false, "threads": {"t-relay": {"last_move_until": null,
            "handled_run": "r0", "retried_run": "r0", "failed_check": {}, "pending": null, "told_none_until": null,
            "failing": {"since_ms": NOW - 60 * MIN, "tries": 3, "next_ms": NOW - 50 * MIN}}}}).to_string()).unwrap();
        let mut h = asking(&f);
        f.fail("r1", ERR);
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        one_failure_is_retried(&h, &out, "an old saved streak");

        // Failing for eight minutes; its last retry worked and his next run started between two passes; that one fails.
        let f = Fake::new(REVIEW_ACCOUNT);
        let mut h = asking(&f);
        for (i, at) in [NOW, NOW + 4 * MIN, NOW + 8 * MIN].into_iter().enumerate() {
            f.fail(&format!("r{i}"), ERR);
            assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], at).await.unwrap(), [Outcome::Retried]);
        }
        f.run("r-his", "running");
        h.step(&f, "t-relay", Role::Relay, &[], NOW + 8 * MIN + 30_000).await.unwrap();
        f.fail("r-his", ERR);
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + 11 * MIN).await.unwrap();
        one_failure_is_retried(&h, &out, "a newer run past the retry");

        // Failing for eight minutes on the main account, then he moved it to the other one, which fails once.
        let f = Fake::new(REVIEW_ACCOUNT);
        let mut h = asking(&f);
        for (i, at) in [NOW, NOW + 4 * MIN, NOW + 8 * MIN].into_iter().enumerate() {
            f.fail(&format!("r{i}"), ERR);
            h.step(&f, "t-relay", Role::Relay, &[], at).await.unwrap();
        }
        f.view.lock().unwrap().instance = TWO.into();
        f.fail("r-two", ERR);
        let out = h.step(&f, "t-relay", Role::Relay, &[], NOW + 10 * MIN).await.unwrap();
        one_failure_is_retried(&h, &out, "another instance");

        // Each retry seen running before it fails is still the streak: ten minutes of them open the outage.
        let f = Fake::new(REVIEW_ACCOUNT);
        let mut h = asking(&f);
        f.fail("r0", ERR);
        h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap();
        for (i, at) in [NOW + 4 * MIN, NOW + 8 * MIN, NOW + FAILING_LIMIT_MS].into_iter().enumerate() {
            let retry = format!("sent-run-{}", i + 1);
            f.run(&retry, "running");
            h.step(&f, "t-relay", Role::Relay, &[], at - MIN).await.unwrap();
            f.fail(&retry, ERR);
            h.step(&f, "t-relay", Role::Relay, &[], at).await.unwrap();
        }
        let d = h.relay_down("t-relay").expect("ten minutes of failed retries: the outage");
        assert_eq!((d.at_ms, d.kind), (NOW + FAILING_LIMIT_MS, crate::text::Down::Failing));
    });
}

/// Review of fix1203, finding 2: an outage that turned out to be the network's took the account's whole `spent` mark
/// away, also one an earlier sign-in failure set. It takes back only its own.
#[test]
fn an_outage_that_becomes_the_network_hold_keeps_an_earlier_sign_in_mark() {
    rt().block_on(async {
        let mut f = Fake::new(REVIEW_ACCOUNT);
        f.providers.push(provider(REVIEW_ACCOUNT, &["claude-opus-5-5"], true));
        let mut h = asking(&f);
        f.fail("r1", EXPIRED);
        h.step(&f, "t-mark", Role::Relay, &[], NOW).await.unwrap();
        assert_eq!(h.relay_down("t-mark").map(|d| d.kind), Some(crate::text::Down::SignIn));
        let mark = h.state.spent[REVIEW_ACCOUNT];
        // He signed in again and the relay went on in place; then ten minutes of plain failures, then the host is down.
        pick("t-mark", REVIEW_ACCOUNT, NOW + MIN);
        assert_eq!(h.step(&f, "t-mark", Role::Relay, &[], NOW + MIN).await.unwrap(), [Outcome::Retried]);
        keep_failing(&f, &mut h, "t-mark", "API Error: 529 overloaded", NOW + 2 * MIN, "r2").await;
        assert_eq!(h.relay_down("t-mark").map(|d| d.kind), Some(crate::text::Down::Failing));
        *f.net.lock().unwrap() = agent::net::Seen::Down(NOW + 13 * MIN);
        h.step(&f, "t-mark", Role::Relay, &[], NOW + 14 * MIN).await.unwrap();
        assert!(h.net_hold("t-mark").is_some() && h.relay_down("t-mark").is_none());
        assert_eq!(h.state.spent.get(REVIEW_ACCOUNT), Some(&mark), "the sign-in's mark stays");
    });
}

/// Review of fix1203, finding 3: Antigravity's "authenticate" failed with no ENOTFOUND while the Mac was offline (3 Dec
/// 17:37:32), and a sign-in or start failure bypassed the network hold: an outage, a spent mark, and for a crewmate a
/// dead account and everyone moved off it. Now it is the network's while the Mac is offline or the host does not answer.
#[test]
fn a_sign_in_or_start_failure_while_offline_is_the_networks_never_the_accounts() {
    const AUTH: &str = "Failed to authenticate: OAuth session expired and could not be refreshed";
    const START: &str = "Claude Code process exited with code 127 before it started";
    const RETRY: u64 = crate::workers::AUTH_RETRY_MS;
    rt().block_on(async {
        // The relay, the Mac offline though the host's last probe passed: held, nothing sent, nothing marked.
        for text in [AUTH, START] {
            let f = Fake::new(REVIEW_ACCOUNT);
            let mut h = asking(&f);
            *f.offline.lock().unwrap() = true;
            f.fail("r1", text);
            for at in [NOW, NOW + MIN, NOW + 20 * MIN] {
                assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], at).await.unwrap(), vec![], "{text}");
            }
            assert!(h.relay_down("t-relay").is_none() && h.net_hold("t-relay").is_some_and(|n| n.run == "r1"), "{text}");
            assert!(f.calls().is_empty(), "{text}: {:?}", f.calls());
            assert!(!h.state.spent.contains_key(REVIEW_ACCOUNT) && h.state.sign_in.values().all(|l| l.is_empty()), "{text}");
            assert!(agent::accounts::gone(REVIEW_ACCOUNT, NOW + 21 * MIN).is_none(), "{text}");
        }
        // The engine alone (no app to ask), the host down: never moved.
        let f = Fake::new(REVIEW_ACCOUNT);
        let mut h = harness(&f);
        *f.net.lock().unwrap() = agent::net::Seen::Down(NOW - MIN);
        f.fail("r1", AUTH);
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap(), vec![]);
        assert_eq!((f.instance().as_str(), f.calls().len()), (REVIEW_ACCOUNT, 0));
        // Online and the host answering after the failure: the sign-in is the account's, as before.
        let f = Fake::new(REVIEW_ACCOUNT);
        let mut h = asking(&f);
        *f.net.lock().unwrap() = agent::net::Seen::Checking;
        f.fail("r1", AUTH);
        assert_eq!(h.step(&f, "t-relay", Role::Relay, &[], NOW).await.unwrap(), vec![]);
        assert!(h.relay_down("t-relay").is_none(), "not before the host is checked");
        *f.net.lock().unwrap() = agent::net::Seen::Up;
        h.step(&f, "t-relay", Role::Relay, &[], NOW + 2_000).await.unwrap();
        assert_eq!(h.relay_down("t-relay").map(|d| d.kind), Some(crate::text::Down::SignIn));
        // A crewmate offline: its retry and a second failure prove nothing; once the Mac is back it is continued in place.
        let f = Fake::new(REVIEW_ACCOUNT);
        let mut h = harness(&f);
        *f.offline.lock().unwrap() = true;
        f.fail("r1", AUTH);
        for at in [NOW, NOW + RETRY, NOW + RETRY + MIN, NOW + 3 * RETRY] {
            assert_eq!(h.step(&f, "t-crew", Role::Crew, &[], at).await.unwrap(), vec![]);
        }
        f.fail("r9", AUTH);
        assert_eq!(h.step(&f, "t-other", Role::Crew, &[], NOW + 3 * RETRY).await.unwrap(), vec![]);
        assert!(f.calls().is_empty(), "no retry, move or evacuation offline: {:?}", f.calls());
        assert!(agent::accounts::gone(REVIEW_ACCOUNT, NOW + 4 * RETRY).is_none() && h.state.sign_in.values().all(|l| l.is_empty()));
        *f.offline.lock().unwrap() = false;
        f.fail("r1", AUTH);
        assert_eq!(h.step(&f, "t-crew", Role::Crew, &[], NOW + 4 * RETRY).await.unwrap(), [Outcome::Retried]);
        assert_eq!(f.calls(), ["send t-crew"]);
        assert!(f.last_sent().contains("not on its account"), "{}", f.last_sent());
        assert!(h.step(&f, "t-crew", Role::Crew, &[], NOW + 4 * RETRY + MIN).await.unwrap().is_empty(), "once");
    });
}
// ---- end fix1203 review ----

#[test]
fn relay_can_check_in_when_binding_is_not_listed() {
    let line=super::bind_line("fixture");
    assert!(line.contains("omits bind_session, check in directly with islands_list"));
    assert!(line.contains("On refusal stop"));
    assert_eq!(line.matches("fixture").count(),1);
}

#[test]
fn repeated_opencode_idle_detach_needs_a_checked_in_holder_inside_cooldown() {
    rt().block_on(async {
        use heimdall_emergency::{binding, mcp};
        let f = Fake::new("opencode_ultra");
        let mut h = harness(&f);
        let view = f.view.lock().unwrap().clone();
        let data = f.data.path();
        let thread = "t-relay";
        let initial = binding::issue(data,thread,&view.instance,NOW).unwrap();
        binding::consume(data,thread,&initial,"old",Some("opencode"),99_999_999,NOW).unwrap();
        let at = NOW + 150_000;
        binding::want(data,thread,Some("opencode"),at);
        h.binding_care(&f,thread,&view,true,at).await.unwrap();
        assert!(f.sent.lock().unwrap().is_empty());
        h.binding_care(&f,thread,&view,false,at+1).await.unwrap();
        let first = token_in(&f.last_sent());
        assert_ne!(initial,first);
        binding::consume(data,thread,&first,"replacement",Some("opencode"),99_999_999,at+2).unwrap();
        let next = at + 150_000;
        binding::want(data,thread,Some("opencode"),next);
        for (session, timestamp) in [("old",at+3),("replacement",at),("replacement",at+3)] {
            std::fs::write(data.join(mcp::CLIENT_FILE),serde_json::json!({"thread":thread,"session":session,"last_ms":timestamp}).to_string()).unwrap();
            h.binding_care(&f,thread,&view,false,next).await.unwrap();
            assert_eq!(f.sent.lock().unwrap().len(), if session=="replacement" && timestamp>at {2} else {1});
        }
        let second = token_in(&f.last_sent());
        assert_ne!(first,second);
        h.binding_care(&f,thread,&view,false,next+1).await.unwrap();
        assert_eq!(f.sent.lock().unwrap().len(),2);
    });
}
