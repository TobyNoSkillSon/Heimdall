use super::*;
use crate::background_call::t3 as bt3;
use agent::accounts::{Kind, Window};
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::Duration;

const ACCT1: &str = "t3:claudeAgent";
const ACCT2: &str = "t3:claudeAgent_claude_code_2";
const HAIKU: &str = "claude-haiku-5-5";

fn m(p: &str, id: &str) -> BackgroundModel { BackgroundModel { provider: p.into(), id: id.into() } }
fn luna() -> BackgroundModel { m("openai", "gpt-6-luna") }
fn world() -> World {
    World { claude: CLAUDE_ACCOUNTS.iter().map(|s| s.to_string()).collect(), quota: None, shared: luna(), opencode: Some("kimi-k3".into()), engine: true, paid: true, now_ms: 1_000 }
}
fn names(steps: &[Step]) -> Vec<String> { steps.iter().map(|s| format!("{}/{}", s.model.provider, s.model.id)).collect() }
/// An endpoint for a table: configured unless its provider is in `missing`.
fn table_endpoint(missing: &'static [&'static str]) -> impl Fn(&BackgroundModel) -> Endpoint {
    move |b: &BackgroundModel| {
        let provider: &'static str = Box::leak(b.provider.clone().into_boxed_str());
        Endpoint { provider, model: Some(b.id.clone()), key: (!missing.contains(&provider)).then(|| "k".into()), ..Default::default() }
    }
}
fn pick_of(steps: &[Step], w: &World, missing: &'static [&'static str], spent: &[&str]) -> Option<String> {
    let spent: Vec<String> = spent.iter().map(|s| s.to_string()).collect();
    choose(steps, w, &table_endpoint(missing), &|p: &str| !spent.iter().any(|s| s == p)).map(|(s, _)| format!("{}/{}", s.model.provider, s.model.id))
}

/// Toby's order (30 Oct 07:37): the other Claude Code account, Codex, OpenCode Go, the local engine, API keys last.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "the personal edition's non-T3 steps (ChatGPT, OpenCode Go, engine, API key); Heimdall T3's chain: heimdall_t3_falls_back_only_to_another_claude_account")]
fn the_fallback_order_table() {
    // The scenario requires two explicitly discovered accounts even on a public Mac.
    let world = || World { claude: vec!["claudeAgent".into(), "claudeAgent_claude_code_2".into()], ..world() };
    let w = world();
    let steps = chain(&m(ACCT2, HAIKU), false, &w);
    assert_eq!(names(&steps), [format!("{ACCT2}/{HAIKU}"), format!("{ACCT1}/{HAIKU}"), "openai/gpt-6-luna".into(), "opencode-go/kimi-k3".into(), "local/".into(), format!("anthropic/{HAIKU}")]);
    assert_eq!(pick_of(&steps, &w, &[], &[]), Some(format!("{ACCT2}/{HAIKU}")), "its pick while usable");
    assert_eq!(pick_of(&steps, &w, &[], &[ACCT2]), Some(format!("{ACCT1}/{HAIKU}")), "account 2 spent: account 1");
    assert_eq!(pick_of(&steps, &w, &[], &[ACCT2, ACCT1]).as_deref(), Some("openai/gpt-6-luna"), "both spent: Codex");
    assert_eq!(pick_of(&steps, &w, &[], &[ACCT2, ACCT1, "openai"]).as_deref(), Some("opencode-go/kimi-k3"), "Codex spent: OpenCode Go");
    assert_eq!(pick_of(&steps, &w, &[], &[ACCT2, ACCT1, "openai", "opencode-go"]).as_deref(), Some("local/"), "then the local engine");
    assert_eq!(pick_of(&steps, &w, &[], &[ACCT2, ACCT1, "openai", "opencode-go", "local"]), Some(format!("anthropic/{HAIKU}")), "the API key last");
    assert_eq!(pick_of(&steps, &w, &[], &[ACCT2, ACCT1, "openai", "opencode-go", "local", "anthropic"]), None, "nothing left: no call");
    // Not configured is skipped like spent; nothing configured: no call.
    assert_eq!(pick_of(&steps, &w, &["openai", "opencode-go"], &[ACCT2, ACCT1]).as_deref(), Some("local/"));
    let none: &'static [&'static str] = &[ACCT1, ACCT2, "openai", "opencode-go", "local", "anthropic"];
    assert_eq!(pick_of(&steps, &w, none, &[]), None);
    // Without OpenCode Go's catalog or the engine, those steps are not there.
    let bare = World { opencode: None, engine: false, ..world() };
    assert_eq!(names(&chain(&m(ACCT2, HAIKU), false, &bare)).len(), 4);
    // Codex runs the shared model when that is a Codex model; a Claude pick's own model goes to the other account and
    // the API key.
    let sol = World { shared: m("openai", "gpt-6.1-sol"), ..world() };
    assert!(names(&chain(&m(ACCT1, "claude-sonnet-5-5"), false, &sol)).contains(&"openai/gpt-6.1-sol".to_string()));
    assert_eq!(names(&chain(&m(ACCT1, "claude-sonnet-5-5"), false, &sol))[1], format!("{ACCT2}/claude-sonnet-5-5"));
    // A Codex pick (Luna) falls to the Claude accounts on Haiku first; "t3:" is the default instance.
    assert_eq!(names(&chain(&luna(), false, &w))[..3], ["openai/gpt-6-luna".to_string(), format!("{ACCT1}/{HAIKU}"), format!("{ACCT2}/{HAIKU}")]);
    let (preferred, alternate) = if crate::edition::PUBLIC { (ACCT1, ACCT2) } else { (ACCT2, ACCT1) };
    assert_eq!(names(&chain(&m("t3:", HAIKU), false, &w))[..2],
        [format!("{preferred}/{HAIKU}"), format!("{alternate}/{HAIKU}")]);
}

/// Review 30 Oct: the paid step (the Anthropic API key) only when Toby allowed it; a custom provider (maybe on this Mac
/// or the private network) never falls back; the quota is read only when the choice depends on it.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "the personal edition's non-T3 steps (ChatGPT, OpenCode Go, engine, API key); Heimdall T3's chain: heimdall_t3_falls_back_only_to_another_claude_account")]
fn the_paid_step_is_opt_in_and_custom_picks_stay_put() {
    let free = World { paid: false, ..world() };
    let steps = chain(&m(ACCT2, HAIKU), false, &free);
    assert!(!names(&steps).iter().any(|n| n.starts_with("anthropic/")), "{:?}", names(&steps));
    assert_eq!(pick_of(&steps, &free, &[], &[ACCT2, ACCT1, "openai", "opencode-go", "local"]), None, "no paid step: no call");
    for p in ["openai-compatible", "anthropic-compatible", ui::LOCAL_ENGINE] {
        assert_eq!(chain(&m(p, "qwen"), false, &world()).len(), 1, "{p}");
    }
    assert!(falls_back(&m(ACCT2, HAIKU)) && falls_back(&luna()) && falls_back(&m("anthropic", HAIKU)) && falls_back(&m("opencode-go", "kimi-k3")));
    let steps = chain(&m(ACCT2, HAIKU), false, &world());
    let step = |i: usize| steps[i].clone();
    assert!(!quota_matters(&steps, &step(4)), "the local engine: no reading");
    assert!(quota_matters(&steps, &step(2)), "Codex: its quota decides");
    assert!(!quota_matters(&steps, &step(1)), "one other Claude account: nothing to rank");
    let three = World { claude: vec!["a".into(), "b".into(), "c".into()], ..world() };
    let steps = chain(&m("t3:a", HAIKU), false, &three);
    assert!(quota_matters(&steps, &steps[1]), "two Claude accounts left: the soonest reset decides");
}

/// Suggestions runs a tool loop: no T3 step, even when its pick or the shared model is on T3.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "the personal edition's non-T3 steps (ChatGPT, OpenCode Go, engine, API key); Heimdall T3's chain: heimdall_t3_falls_back_only_to_another_claude_account")]
fn a_tool_loop_skips_every_t3_backend() {
    let w = World { shared: m(ACCT2, HAIKU), ..world() };
    let steps = chain(&m(ACCT2, HAIKU), true, &w);
    assert!(steps.iter().all(|s| !s.model.provider.starts_with("t3:")), "{:?}", names(&steps));
    assert_eq!(names(&steps)[0], "openai/gpt-6-luna");
    assert_eq!(names(&chain(&luna(), true, &world())), ["openai/gpt-6-luna", "opencode-go/kimi-k3", "local/", &format!("anthropic/{HAIKU}")]);
}

/// A local pick never falls back to the cloud.
#[test]
fn a_local_pick_stays_local() {
    assert_eq!(names(&chain(&m(ui::LOCAL_ENGINE, ""), false, &world())), ["local/"]);
}

fn acct(i: &str, used: f64, reset: u64) -> AccountQuota {
    AccountQuota { instance: i.into(), kind: if i == "codex" { Kind::Codex } else { Kind::Claude },
        windows: vec![Window { name: "5-hour".into(), used_percent: Some(used), resets_at_ms: Some(reset) }], reached: None, error: None }
}

/// With three Claude accounts, the earliest reset among those not spent goes first; a spent Codex account is skipped.
#[test]
fn the_account_that_renews_soonest_goes_first() {
    let now = 1_000;
    let w = World { claude: vec!["a".into(), "b".into(), "c".into(), "d".into()],
        quota: Some(vec![acct("a", 100.0, now + 60_000), acct("b", 40.0, now + 7_200_000), acct("c", 70.0, now + 900_000), acct("codex", 100.0, now + 3_600_000)]), ..world() };
    let steps = chain(&m("t3:b", HAIKU), false, &w);
    assert_eq!(names(&steps)[..3], [format!("t3:b/{HAIKU}"), format!("t3:c/{HAIKU}"), format!("t3:d/{HAIKU}")], "c renews before d (unknown), a is spent");
    assert!(!names(&steps).iter().any(|n| n.starts_with("openai/")), "Codex spent");
    assert_eq!(pick_of(&steps, &w, &[], &["t3:b"]).as_deref(), Some(&*format!("t3:c/{HAIKU}")));
    // The pick's own account spent by its quota: the next one, without a failed call first (the others unread: T3's order).
    let spent_pick = World { quota: Some(vec![acct("b", 100.0, now + 60_000)]), ..w.clone() };
    assert_eq!(pick_of(&chain(&m("t3:b", HAIKU), false, &spent_pick), &spent_pick, &[], &[]).as_deref(), Some(&*format!("t3:a/{HAIKU}")));
}

/// A T3 that never answers (each test that calls it registers its own).
struct Quiet;
#[async_trait::async_trait]
impl bt3::Calls for Quiet {
    async fn call(&self, name: &str, _: Value, _: Duration) -> anyhow::Result<Value> { anyhow::bail!("{name}: not expected") }
}

fn app_state(t3: Arc<dyn bt3::Calls>) -> Arc<Mutex<Vec<Vec<(Task, String, String)>>>> {
    bt3::set_calls(t3, std::env::temp_dir().join("heimdall-fallback-test"), bt3::Limits::default());
    crate::background_model::publish(&luna(), &[]);
    crate::background_model::publish_tasks(&crate::background_model::with_task_model(&[], Task::Islands, Some(m(ACCT2, HAIKU))));
    crate::background_model::publish_engine(true);
    let seen = Arc::new(Mutex::new(vec![]));
    let keep = seen.clone();
    set_routes_sink(Arc::new(move |r| keep.lock().unwrap().push(r)));
    seen
}

/// The app's path: a spent account moves the task, the sign lists it, and the first call after the reset is on its
/// pick again (the sign sent again, empty).
#[test]
#[cfg_attr(feature = "relay-only", ignore = "the personal edition's non-T3 steps (ChatGPT, OpenCode Go, engine, API key); Heimdall T3's chain: heimdall_t3_falls_back_only_to_another_claude_account")]
fn a_spent_pick_moves_the_task_and_it_returns_after_the_reset() {
    let seen = app_state(Arc::new(Quiet));
    let now = agent::now_ms();
    let e = crate::background_model::task_endpoint(Task::Islands);
    assert_eq!((e.provider, e.key.is_some()), (ACCT2, true));
    assert!(routes().is_empty() && seen.lock().unwrap().is_empty());
    crate::background_gate::quota_spent(ACCT2, Some(now + 300), now);
    let e = crate::background_model::task_endpoint(Task::Islands);
    assert_eq!((e.provider, e.model.as_deref()), (ACCT1, Some(HAIKU)), "the other Claude Code account");
    assert_eq!(routes(), [(Task::Islands, ACCT1.to_string(), HAIKU.to_string())]);
    // T3 itself down: both accounts skipped; Codex is not signed in here, so the local engine.
    crate::background_gate::backend_down(crate::background_gate::T3_ALL, "test", now);
    let e = crate::background_model::task_endpoint(Task::Islands);
    assert_eq!(e.provider, ui::LOCAL_ENGINE);
    assert_eq!(seen.lock().unwrap().last().unwrap(), &vec![(Task::Islands, ui::LOCAL_ENGINE.to_string(), String::new())]);
    // The other tasks keep their own pick (Luna, not signed in here: no call, and no move).
    assert!(crate::background_model::task_endpoint(Task::Plan).key.is_none());
    assert!(!routes().iter().any(|(t, ..)| *t == Task::Plan));
    // The reset passes and T3 answers again: back on its pick, the sign cleared.
    crate::background_gate::quota_back(crate::background_gate::T3_ALL);
    std::thread::sleep(Duration::from_millis(350));
    let e = crate::background_model::task_endpoint(Task::Islands);
    assert_eq!(e.provider, ACCT2);
    assert!(routes().is_empty());
    assert_eq!(seen.lock().unwrap().last().unwrap(), &Vec::<(Task, String, String)>::new());
}

/// Suggestions with the shared model on T3: its calls never go to T3 (a tool loop), and a T3 pick is refused.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "the personal edition's non-T3 steps (ChatGPT, OpenCode Go, engine, API key); Heimdall T3's chain: heimdall_t3_falls_back_only_to_another_claude_account")]
fn suggestions_never_run_on_t3() {
    app_state(Arc::new(Quiet));
    crate::background_model::publish(&m(ACCT2, HAIKU), &[]);
    let e = crate::background_model::task_endpoint(Task::Suggestions);
    assert_eq!(e.provider, ui::LOCAL_ENGINE);
    assert_eq!(routes(), [(Task::Suggestions, ui::LOCAL_ENGINE.to_string(), String::new())]);
    assert!(!crate::background_model::task_accepts(Task::Suggestions, &m(ACCT1, HAIKU)));
    assert!(crate::background_model::task_accepts(Task::Suggestions, &luna()) && crate::background_model::task_accepts(Task::Islands, &m(ACCT1, HAIKU)));
}

/// No switch in the middle of a call: a call that started on account 2 and met its usage limit fails there (nothing is
/// launched on another account during it); only the next call moves.
#[test]
fn a_call_never_switches_backend_midway() {
    static LAUNCHES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    struct Spent;
    #[async_trait::async_trait]
    impl bt3::Calls for Spent {
        async fn call(&self, name: &str, args: Value, _: Duration) -> anyhow::Result<Value> {
            let reset = agent::now_ms() / 1000 + 3600;
            Ok(match name {
                "t3_project_list" => json!({"projects": [{"id": "p", "workspaceRoot": std::env::temp_dir().join("heimdall-fallback-midcall")}]}),
                "t3_thread_launch" => { LAUNCHES.lock().unwrap().push(args["modelSelection"]["instanceId"].as_str().unwrap().into()); json!({"threadId": "th", "runId": "r"}) }
                "t3_thread_wait" => json!({"status": "completed", "timedOut": false}),
                "t3_thread_read" => json!({"thread": {"status": "idle"}, "items": [{"position": 1, "itemId": "i", "type": "assistant_message", "status": "completed", "text": format!("Claude AI usage limit reached|{reset}")}], "hasMore": false}),
                "t3_thread_organize" | "t3_thread_interrupt" => json!({}),
                other => panic!("{other}"),
            })
        }
    }
    app_state(Arc::new(Spent));
    bt3::set_calls(Arc::new(Spent), std::env::temp_dir().join("heimdall-fallback-midcall"), bt3::Limits::default());
    let e = crate::background_model::task_endpoint(Task::Islands);
    assert_eq!(e.provider, ACCT2);
    let c = crate::background_call::Call { job: "island agent", model: HAIKU.into(), system: "s", schema: json!({"type": "object"}), effort: "low", prompt: "x".into(), history: Vec::new(), session: None };
    assert!(crate::background_call::ask_blocking(&e, &c).is_err(), "the call fails on account 2");
    assert_eq!(*LAUNCHES.lock().unwrap(), ["claudeAgent_claude_code_2"], "nothing launched elsewhere during the call");
    assert_eq!(crate::background_model::task_endpoint(Task::Islands).provider, ACCT1, "the next call moves");
}

/// Review 30 Oct: the sign clears when it stops being true, not at the task's next call: the task turned off, its pick
/// changed, or its pick answering again; each change sends the list once.
#[test]
fn the_sign_clears_without_waiting_for_the_next_call() {
    let seen = app_state(Arc::new(Quiet));
    let now = agent::now_ms();
    crate::background_gate::quota_spent(ACCT2, Some(now + 3_600_000), now);
    assert_eq!(crate::background_model::task_endpoint(Task::Islands).provider, ACCT1);
    // Its pick answers again (another call's success): cleared at once.
    crate::background_gate::quota_back(ACCT2);
    assert!(routes().is_empty() && seen.lock().unwrap().last().unwrap().is_empty());
    // Turned off.
    crate::background_gate::quota_spent(ACCT2, Some(now + 3_600_000), now);
    crate::background_model::task_endpoint(Task::Islands);
    crate::background_model::publish(&luna(), &["islands".into()]);
    refresh_routes();
    assert!(routes().is_empty());
    // A new pick.
    crate::background_model::publish(&luna(), &[]);
    crate::background_model::task_endpoint(Task::Islands);
    assert_eq!(routes().len(), 1);
    crate::background_model::publish_tasks(&crate::background_model::with_task_model(&[], Task::Islands, Some(m(ACCT1, HAIKU))));
    refresh_routes();
    assert!(routes().is_empty());
    let sent = seen.lock().unwrap().clone();
    assert_eq!(sent.iter().filter(|r| r.is_empty()).count(), 3, "one empty list per clearing: {sent:?}");
    refresh_routes();
    assert_eq!(seen.lock().unwrap().len(), sent.len(), "nothing changed: nothing sent");
}

/// The accounts' quota reading at the app's path: account 1 shows spent, so a task off account 2 skips it too.
#[test]
#[cfg_attr(feature = "relay-only", ignore = "the personal edition's non-T3 steps (ChatGPT, OpenCode Go, engine, API key); Heimdall T3's chain: heimdall_t3_falls_back_only_to_another_claude_account")]
fn the_quota_reading_skips_a_spent_account() {
    struct Never;
    impl agent::accounts::QuotaSource for Never {
        fn read(&self) -> anyhow::Result<Vec<AccountQuota>> { anyhow::bail!("not read in this test") }
    }
    app_state(Arc::new(Quiet));
    let now = agent::now_ms();
    set_quota_board(agent::accounts::Board::with(Arc::new(Never), vec![acct("claudeAgent", 100.0, now + 3_600_000)], now));
    crate::background_gate::quota_spent(ACCT2, Some(now + 3_600_000), now);
    assert_eq!(crate::background_model::task_endpoint(Task::Islands).provider, ui::LOCAL_ENGINE);
}

/// A pick that is only down (a 5xx, overloaded, unreachable) moves when there is somewhere else to go; with nowhere else
/// it is tried again on the next pass, as before the fallback. A spent pick with nowhere else makes no call.
#[test]
fn a_down_pick_is_retried_when_nothing_else_is_usable() {
    app_state(Arc::new(Quiet));
    let now = agent::now_ms();
    crate::background_gate::backend_down(ACCT2, "API Error: 529 overloaded", now);
    // With a second backend: it moves.
    assert_eq!(crate::background_model::task_endpoint(Task::Islands).provider, ACCT1);
    // Without one (the other account down too, no engine, nothing else connected here): its pick, tried again.
    crate::background_gate::backend_down(ACCT1, "HTTP 503", now);
    crate::background_model::publish_engine(false);
    let e = crate::background_model::task_endpoint(Task::Islands);
    assert_eq!((e.provider, e.key.is_some()), (ACCT2, true), "nowhere else: the pick again");
    assert!(routes().is_empty(), "on its pick: no sign");
    assert!(crate::background_gate::quota_check(ACCT2, now + 1).is_ok(), "a down backend is not refused");
    // Spent with nowhere else: no call.
    crate::background_gate::quota_spent(ACCT2, Some(now + 3_600_000), now);
    assert!(crate::background_model::task_endpoint(Task::Islands).key.is_none());
}

/// Bug note 2026-11-08T02-03-49: a limit a background call met counts for the T3 tasks' account choice before the next
/// reading shows it; an account the reading already shows spent, or one with no limit seen, is left as it is.
#[test]
fn a_limit_a_background_call_met_marks_the_account_in_the_reading() {
    let now = agent::now_ms();
    let reading = vec![acct("claudeAgent", 40.0, now + 86_400_000), acct("claudeAgent_claude_code_2", 3.0, now + 86_400_000)];
    assert_eq!(with_seen_limits(reading.clone(), now), reading, "nothing seen: the reading as it was");
    crate::background_gate::quota_spent(ACCT1, Some(now + 3_600_000), now);
    let seen = with_seen_limits(reading.clone(), now);
    assert_eq!(accounts::spent_until(&seen[0], now), Some(now + 3_600_000));
    assert!(accounts::usable(&seen[1], now));
    assert_eq!(t3::failover::default_account(&["claudeAgent", "claudeAgent_claude_code_2"], &seen, &[], now).as_deref(), Some("claudeAgent_claude_code_2"));
}

/// Night 8 Nov log sweep, finding 7 (6 Nov 13:23, 13:37, 14:08): a blocking job's call that meets a usage limit, in
/// ChatGPT's wording that names no reset, is marked spent by the shared fault rule and goes once more, at once, on the
/// fallback; the job's next call starts there. A job's own failure is not tried again.
#[test]
fn a_blocking_call_that_meets_a_usage_limit_runs_once_more_on_the_fallback() {
    const SHARING: &str = "The ChatGPT user has reached their Subscription Sharing usage limit. Ask the user to try again after their usage limit resets or use an API key instead.";
    assert_eq!(crate::background_gate::fault(None, SHARING), Some(crate::background_gate::Fault::Spent));
    app_state(Arc::new(Quiet));
    let resolve = || crate::background_model::task_endpoint(Task::Islands);
    let asked = Mutex::new(Vec::<String>::new());
    let call = |e: &Endpoint| -> anyhow::Result<&'static str> {
        asked.lock().unwrap().push(e.provider.to_owned());
        if e.provider == ACCT2 {
            let now = agent::now_ms();
            crate::background_gate::mark_fault(e.provider, crate::background_gate::fault(None, SHARING), None, SHARING, now);
            anyhow::bail!("the model failed: {SHARING}");
        }
        Ok("named")
    };
    assert_eq!(once_more_blocking(resolve(), &resolve, call).unwrap(), "named");
    assert_eq!(*asked.lock().unwrap(), [ACCT2, ACCT1], "the pick once, then the fallback at once");
    assert_eq!(resolve().provider, ACCT1, "the next call starts on the fallback");
    let bad = once_more_blocking(resolve(), &resolve, |_| -> anyhow::Result<()> { anyhow::bail!("not JSON") });
    assert!(bad.is_err(), "a job's own failure is returned as it was");
}

/// Cleanup 14 Nov (DEC-25): before T3 lists its instances the public edition falls back only to T3's default Claude
/// instance, never to the name of Toby's second account; the personal edition keeps both.
#[test]
fn the_public_edition_knows_only_the_default_claude_account_before_t3_lists_its_own() {
    if cfg!(feature = "public") {
        assert_eq!(CLAUDE_ACCOUNTS, ["claudeAgent"]);
    } else {
        assert_eq!(CLAUDE_ACCOUNTS, ["claudeAgent", "claudeAgent_claude_code_2"]);
    }
}

// ---- t3native ----
/// Review F28: Heimdall T3 has no ChatGPT sign-in, OpenCode Go, engine or API key, so a task falls back only to another
/// Claude Code account through T3, whatever the world says; a tool loop (Suggestions) has nowhere to run.
#[test]
#[cfg(feature = "relay-only")]
fn heimdall_t3_falls_back_only_to_another_claude_account() {
    let w = world();
    let steps = chain(&m(ACCT2, HAIKU), false, &w);
    assert_eq!(names(&steps), [format!("{ACCT2}/{HAIKU}"), format!("{ACCT1}/{HAIKU}")]);
    assert_eq!(pick_of(&steps, &w, &[], &[ACCT2]), Some(format!("{ACCT1}/{HAIKU}")), "account 2 spent: account 1");
    assert_eq!(pick_of(&steps, &w, &[], &[ACCT2, ACCT1]), None, "both spent: no call");
    assert!(chain(&m(ACCT2, HAIKU), true, &w).is_empty(), "a tool loop: nowhere to run");
}

/// The app's path, Toby 21 Nov: Suggestions in Heimdall T3 (shared model on T3) runs on that T3 instance
/// (`suggester::t3`), falls back to the other Claude account like any task, and a T3 pick for it is accepted.
#[test]
#[cfg(feature = "relay-only")]
fn heimdall_t3_suggestions_run_on_t3() {
    app_state(Arc::new(Quiet));
    crate::background_model::publish(&m(ACCT2, HAIKU), &[]);
    let e = crate::background_model::task_endpoint(Task::Suggestions);
    assert_eq!((e.provider, e.key.is_some(), e.model.as_deref()), (ACCT2, true, Some(HAIKU)));
    assert!(routes().is_empty(), "on its pick: no sign");
    assert!(crate::background_model::task_accepts(Task::Suggestions, &m(ACCT1, HAIKU)));
    assert!(!crate::background_model::tool_task(Task::Suggestions));
}

// ---- public-t3 (t3pub/edition, 28 Nov) ----
/// Without a Claude account, the public edition's background jobs have T3's other agents, each on its small model.
#[test]
fn public_t3_background_jobs_can_run_on_another_t3_agent() {
    let model = |id: &str| ui::T3Model { id: id.into(), name: id.into(), efforts: vec![], default_effort: None };
    let inst = |i: &str, models: Vec<ui::T3Model>| ui::T3Instance { instance: i.into(), name: i.into(), driver: i.into(), models };
    let steps = other_agents(&[inst("claudeAgent", vec![model("claude-haiku-5-5")]), inst("codex", vec![model("gpt-6.2-sol"), model("gpt-6-luna")]),
        inst("grok", vec![model("grok-5")]), inst("empty", vec![])]);
    let got: Vec<(String, String)> = steps.into_iter().map(|s| (s.model.provider, s.model.id)).collect();
    assert_eq!(got, [("t3:codex".to_string(), "gpt-6-luna".to_string()), ("t3:grok".into(), "grok-5".into())]);
}

// ---- night1130 accounts-routing ----
/// Bug note 2026-11-30T07-13-55 (06:57-07:01: Goals, Plan refresher and Day timeline failed on Claude code 2's lapsed
/// payment every pass, and nobody was told): the lapsed payment pauses the account's jobs, a job with another allowed
/// account moves there, one with nowhere to go makes no call and the agent hears it once, and the account is skipped by
/// every choice until a try works.
#[test]
fn a_lapsed_payment_pauses_the_job_and_tells_the_agent_once() {
    const PAST_DUE: &str = "Claude Code can't use your Claude subscription, usually because a payment is past due";
    agent::accounts::isolate_this_thread();
    app_state(Arc::new(Quiet));
    crate::background_model::publish_engine(false);
    let told = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let t = told.clone();
    set_notice_sink(Arc::new(move |id, text| t.lock().unwrap().push((id, text))));
    let now = agent::now_ms();
    let fault = crate::background_gate::fault(None, PAST_DUE);
    assert_eq!(fault, Some(crate::background_gate::Fault::Gone(agent::accounts::GoneReason::Billing)));
    crate::background_gate::mark_fault(ACCT2, fault, None, PAST_DUE, now);
    assert!(agent::accounts::gone("claudeAgent_claude_code_2", now).is_some(), "skipped by every account choice");
    assert!(crate::background_gate::quota_check(ACCT2, now + 1).is_err(), "no call on it until a try is due");
    // The main account is allowed and answers: the job moves there.
    assert_eq!(crate::background_model::task_endpoint(Task::Islands).provider, ACCT1);
    assert!(told.lock().unwrap().is_empty(), "moved, not paused: nothing to decide");
    // Toby allows only account 2 (his list): nowhere else to go; no call, one notice.
    agent::accounts::set_allowed(Some(vec!["claudeAgent_claude_code_2".into()]));
    for _ in 0..3 { assert!(crate::background_model::task_endpoint(Task::Islands).key.is_none()); }
    let got = told.lock().unwrap().clone();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].0.starts_with("background-paused:islands:"));
    assert!(got[0].1.starts_with("Background job Islands is paused: Claude code 2 cannot answer: its payment is past due"), "{}", got[0].1);
    assert!(got[0].1.contains("settings background_task, item islands, false"), "{}", got[0].1);
    // Paid again, a try works: the job runs on its pick, and a later pause is news again.
    crate::background_gate::quota_back(ACCT2);
    assert!(agent::accounts::gone_record("claudeAgent_claude_code_2").is_none());
    assert_eq!(crate::background_model::task_endpoint(Task::Islands).provider, ACCT2);
}

/// Toby, 30 Nov 10:05: a job never falls back onto an account he did not allow, and one whose own pick is off his list
/// moves to an allowed account.
#[test]
fn background_jobs_use_only_allowed_accounts() {
    agent::accounts::isolate_this_thread();
    app_state(Arc::new(Quiet));
    crate::background_model::publish_engine(false);
    let now = agent::now_ms();
    agent::accounts::set_allowed(Some(vec!["claudeAgent".into()]));
    assert_eq!(crate::background_model::task_endpoint(Task::Islands).provider, ACCT1, "its pick (account 2) is off the list");
    assert_eq!(routes(), [(Task::Islands, ACCT1.to_string(), HAIKU.to_string())]);
    agent::accounts::set_allowed(Some(vec!["claudeAgent_claude_code_2".into()]));
    crate::background_gate::quota_spent(ACCT2, Some(now + 3_600_000), now);
    assert!(crate::background_model::task_endpoint(Task::Islands).key.is_none(), "spent, and the main account not allowed: no call");
}
// ---- end night1130 accounts-routing ----

/// ---- custom1204 allow ---- Found live 4 Dec 22:11: Background Tasks ▸ Model on the Custom Qwen (OpenCode in T3), with
/// `opencode` off the allowed accounts, ran its jobs on Haiku with only a log line. A Custom model is the user's own
/// endpoint: it never moves to a cloud account; off the list it pauses and the agent is told once, and once the
/// instance is allowed (the connect adds it) the job runs on it.
#[test]
fn a_custom_pick_never_falls_back_and_its_pause_is_told() {
    const QWEN: &str = "heimdall-custom/unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_M";
    const OPENCODE: &str = "t3:opencode";
    assert!(!falls_back(&m(OPENCODE, QWEN)) && falls_back(&m(OPENCODE, "opencode-go/glm-5.3-flash")));
    assert_eq!(names(&chain(&m(OPENCODE, QWEN), false, &world())), [format!("{OPENCODE}/{QWEN}")], "no cloud step");
    agent::accounts::isolate_this_thread();
    app_state(Arc::new(Quiet));
    crate::background_model::publish_engine(false);
    crate::background_model::publish_tasks(&crate::background_model::with_task_model(&[], Task::Islands, Some(m(OPENCODE, QWEN))));
    let told = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let t = told.clone();
    set_notice_sink(Arc::new(move |id, text| t.lock().unwrap().push((id, text))));
    agent::accounts::set_allowed(Some(vec!["claudeAgent".into(), "codex".into(), "antigravity".into()]));
    for _ in 0..3 {
        let e = crate::background_model::task_endpoint(Task::Islands);
        assert!(e.key.is_none(), "not moved to {}", e.provider);
    }
    assert!(routes().is_empty(), "no route to another account");
    let got = told.lock().unwrap().clone();
    assert_eq!(got.len(), 1, "told once: {got:?}");
    assert!(got[0].1.contains("is not on the accounts") && got[0].1.contains("a Custom model is never moved"), "{}", got[0].1);
    // The connect put `opencode` on the list: the job runs on its pick.
    agent::accounts::set_allowed(Some(vec!["claudeAgent".into(), "codex".into(), "antigravity".into(), "opencode".into()]));
    let e = crate::background_model::task_endpoint(Task::Islands);
    assert_eq!((e.provider, e.model.as_deref(), e.key.is_some()), (OPENCODE, Some(QWEN), true));
}

#[cfg(feature="relay-only")]
#[test]
fn ultra_only_blocks_shared_overrides_suggestions_and_retries() {
    use crate::background_model as bg;
    app_state(Arc::new(Quiet));
    let ultra = m("t3:opencode_ultra","google-ai-plan/gemini-helium");
    let other = m(ACCT2, HAIKU);
    bg::publish(&ultra,&[]);
    bg::publish_tasks(&bg::with_task_model(&[],Task::Suggestions,Some(other.clone())));
    for task in [Task::Islands,Task::Plan,Task::Goals,Task::VoiceNames,Task::DayTimeline,Task::Suggestions] {
        let e = bg::task_endpoint(task);
        assert!(e.key.is_none());
        assert_eq!(e.provider,ultra.provider);
    }
    bg::publish(&other,&[]);
    bg::publish_tasks(&bg::with_task_model(&[],Task::Suggestions,Some(ultra.clone())));
    assert!(bg::task_endpoint(Task::Suggestions).key.is_none());
    assert!(bg::task_endpoint(Task::Plan).key.is_some());
    for model in [ultra,m("t3:opencode_ultra","other"),m("t3:opencode","google-ai-plan/gemini-helium")] {
        assert!(!falls_back(&model));
        for tools in [false,true] { assert!(chain(&model,tools,&world()).is_empty()); }
        let first = table_endpoint(&[])(&model);
        let next = table_endpoint(&[])(&other);
        assert!(elsewhere(&first,next,&anyhow::anyhow!("spent")).is_none());
        assert!(bt3::endpoint(&model.provider,&model.id).key.is_none());
    }
}

#[cfg(feature="relay-only")]
#[test]
fn ultra_only_exact_listed_helium_or_pause() {
    use crate::{background_model as bg, background_gate as gate};
    app_state(Arc::new(Quiet));
    let p = "t3:opencode_ultra";
    let id = "google-ai-plan/gemini-helium";
    let pick = m(p,id);
    let mut catalog = json!({"providers":[{"providerInstanceId":"opencode_ultra","driverKind":"opencode",
        "canRunChildTask":true,"models":[{"id":id}]}]});
    bg::publish(&pick,&[]);
    bg::publish_fallback_paid(true);
    let ready = || bg::task_endpoint(Task::Suggestions).key.is_some();
    assert!(!ready());
    bt3::publish_catalog(&catalog);
    for task in [Task::Islands, Task::Plan, Task::Goals, Task::VoiceNames, Task::DayTimeline, Task::Suggestions] {
        bg::publish_tasks(&bg::with_task_model(&[],task,Some(m(ACCT2, HAIKU))));
        let e = bg::task_endpoint(task);
        assert_eq!((e.provider,e.model.as_deref(),e.key.is_some()),(p,Some(id),true));
    }
    assert!(route(None,pick.clone(),true).key.is_none());
    assert!(bt3::endpoint(p,"google-ai-plan/gemini-4-neon").key.is_none());
    assert!(bt3::endpoint("t3:opencode",id).key.is_none());
    agent::accounts::set_allowed(Some(vec!["codex".into()]));
    assert!(!ready());
    agent::accounts::set_allowed(None);
    let now = agent::now_ms();
    gate::quota_spent(p,Some(now+60000),now);
    assert!(!ready());
    gate::quota_back(p);
    assert!(ready());
    bt3::catalog_unavailable();
    assert!(!ready());
    catalog["providers"][0]["enabled"]=json!(false);
    bt3::publish_catalog(&catalog);
    assert!(!ready());
    catalog["providers"][0]["enabled"]=json!(true);
    bt3::publish_catalog(&catalog);
    assert!(ready());
    gate::backend_down(p,"API Error: 529 overloaded",now);
    assert!(!ready());
}

#[test]
fn glimmer_offline_dedups_notice_and_falls_back_or_pauses_quietly() {
    use crate::{background_gate as gate, background_model as bg};
    agent::accounts::isolate_this_thread();
    app_state(Arc::new(Quiet));
    let id = "meta-models/Muse-Glimmer-1.5-30B-GGUF:INT4-Q4_K";
    let pick = m("t3:muse", id);
    bg::publish(&pick, &[]);
    let catalog = json!({"providers":[
        {"providerInstanceId":"muse","driverKind":"muse","displayName":"Muse Code","models":[{"id":id}]},
        {"providerInstanceId":"antigravity","driverKind":"antigravity","displayName":"Antigravity","models":[{"id":"gemini-4-flash"}]}
    ]});
    bt3::publish_catalog(&catalog);
    let notices = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let sent = notices.clone();
    set_notice_sink(Arc::new(move |id, text| sent.lock().unwrap().push((id, text))));

    // Repeated offline failures only emit ONE notice until Glimmer succeeds again.
    glimmer_failed("island agent", false);
    glimmer_failed("island agent", false);
    glimmer_failed("island agent", false);
    assert_eq!(notices.lock().unwrap().len(), 1, "no repeated Glimmer failure spam");
    assert!(glimmer_unreachable(&anyhow::anyhow!("error sending request for url (http://127.0.0.1:8127/v1): connection refused")));
    assert!(!glimmer_unreachable(&anyhow::anyhow!("invalid JSON schema")));

    // When Glimmer is marked down, route falls back to an allowed fast T3 account (e.g. Gemini Flash).
    agent::accounts::set_allowed(Some(vec!["antigravity".into()]));
    let now = agent::now_ms();
    gate::backend_down("t3:muse", "connection refused", now);
    let e = bg::task_endpoint(Task::Islands);
    assert_eq!(e.provider, "t3:antigravity");
    assert_eq!(e.model.as_deref(), Some("gemini-4-flash"));

    // With no allowed fast fallback, route pauses quietly with at most one pause notice.
    agent::accounts::set_allowed(Some(vec!["muse".into()]));
    let e2 = bg::task_endpoint(Task::Islands);
    assert!(e2.key.is_none());
    let e3 = bg::task_endpoint(Task::Islands);
    assert!(e3.key.is_none());
    assert_eq!(notices.lock().unwrap().len(), 2, "one initial failure + one pause notice, never spammed");

    // Recovery clears the dedup state and returns to Glimmer.
    gate::quota_back("t3:muse");
    glimmer_succeeded("island agent");
    let e4 = bg::task_endpoint(Task::Islands);
    assert_eq!(e4.provider, "t3:muse");
    assert!(e4.key.is_some());
    agent::accounts::set_allowed(None);
}
