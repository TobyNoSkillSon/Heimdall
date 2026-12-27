use super::*;

fn args(s: &[&str]) -> Args {
    parse(&s.iter().map(|a| a.to_string()).collect::<Vec<_>>()).unwrap()
}

#[test]
fn flags_parse_and_refuse_what_the_reference_does_not_list() {
    let a = args(&["--defaults", "--provider", "claude-code", "--decider-precision", "8", "--mark", "sparkle", "--name", "Juno", "--json"]);
    assert_eq!((a.defaults, a.provider.as_deref(), a.precision.as_deref(), a.mark.as_deref(), a.name.as_deref(), a.json), (true, Some(if T3_ONLY { "t3" } else { "claude-code" }), Some("8bit"), Some("sparkle"), Some("Juno"), true));
    assert_eq!(args(&["--check"]).mode, Mode::Check);
    assert_eq!(args(&["--wait", "--timeout", "60"]).timeout, Some(60));
    let bad = |s: &[&str]| parse(&s.iter().map(|a| a.to_string()).collect::<Vec<_>>()).is_err();
    assert!(bad(&["--provider", "anthropic"]), "no API-key provider in Setup");
    assert!(bad(&["--decider-precision", "6"]));
    assert!(bad(&["--provider", "custom"]), "custom needs its URL");
    assert!(bad(&["--custom-key", "sk-secret"]), "a key is never a flag's value; only the variable's name is");
    assert!(bad(&["--mark", "dragon"]));
}

#[test]
fn defaults_take_the_agent_the_command_runs_in() {
    let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
    assert_eq!(default_provider(env(&[("CLAUDECODE", "1")])), Some("claude-code"));
    assert_eq!(default_provider(env(&[("CODEX_HOME", "/Users/a/.codex")])), Some("codex"));
    assert_eq!(default_provider(env(&[])), None, "the one question");
}

/// The command's choices are the Setup window's own actions, in its order (docs/setup.md).
#[test]
fn each_choice_is_the_windows_own_actions() {
    use ui::UiAction as A;
    let none = Context::default();
    assert_eq!(actions_for(&Command::Provider { provider: "claude-code".into() }, &none), [A::ClaudeViaT3, A::InstallT3], "T3 Code installed when missing");
    let t3 = Context { t3_ready: true, ..none.clone() };
    assert_eq!(actions_for(&Command::Provider { provider: "claude-code".into() }, &t3), [A::ClaudeViaT3, A::ConnectT3]);
    assert_eq!(actions_for(&Command::Provider { provider: "codex".into() }, &none), [A::StartProviderLogin { provider: "openai".into() }]);
    let local = Context { engine_download: Some(("qwen3.8-27b".into(), "UD-Q4_K_XL".into())), ..none.clone() };
    assert_eq!(actions_for(&Command::Provider { provider: "local".into() }, &local),
        [A::SetEngine(true), A::DownloadEngineModel { id: "qwen3.8-27b".into(), quant: "UD-Q4_K_XL".into(), then_select: true }]);
    assert_eq!(actions_for(&Command::DeciderPrecision { precision: "8bit".into() }, &none), [A::SetDeciderPrecision("8bit".into()), A::StartModelDownloads]);
    // A mark brings its persona; a --name given comes after it (`commands` orders them).
    let mark = actions_for(&Command::Mark { mark: "sparkle".into() }, &none);
    assert_eq!(mark[1], A::Identity(ui::identity::IdentityAction::SetName("Lumi".into())));
    let a = args(&["--mark", "sparkle", "--name", "Juno"]);
    let c = commands(&a, None);
    assert!(c.iter().position(|c| matches!(c, Command::Mark { .. })) < c.iter().position(|c| matches!(c, Command::Name { .. })));
    assert_eq!(actions_for(&Command::OpenPermissions, &none), [A::SetupAllowed, A::RequestSystemAudio]);
    // The home move relaunches Heimdall: it goes last, after every other choice (review 5 Nov).
    let h = commands(&args(&["--home", "/Users/a/Work", "--t3", "connect", "--arsenal", "add", "--name", "Juno"]), None);
    assert!(matches!(h.last(), Some(Command::Home { .. })), "{h:?}");
    assert_eq!(actions_for(&Command::Finish, &none), [A::SetupDone]);
    assert_eq!(actions_for(&Command::Arsenal, &Context { arsenal_found: true, ..none.clone() }), if T3_ONLY { vec![] } else { vec![A::SetArsenal(true)] }, "nothing uses it in the relay-only public edition");
    // --defaults with claude-code connects T3 Code (the user's yes, given to their agent).
    let d = commands(&args(&["--defaults"]), Some("claude-code"));
    assert!(d.contains(&Command::T3 { connect: true }) && d.contains(&Command::DeciderPrecision { precision: "4bit".into() }));
}

#[test]
fn requests_round_trip_once_and_never_carry_a_key() {
    let dir = tempfile::tempdir().unwrap();
    let c = vec![Command::Provider { provider: "codex".into() }, Command::Name { name: "Juno".into() }];
    let path = write_request(dir.path(), &c).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.to_lowercase().contains("key"), "{text}");
    std::fs::write(dir.path().join("setup/requests/0-bad.json"), "not json").unwrap();
    assert_eq!(take_requests(dir.path()), c, "the bad one is dropped, the good one read");
    assert!(take_requests(dir.path()).is_empty(), "each is taken once");
}

/// `--check` reads the window's own rows: a red row with a step to go back to needs the user; the agent failing is 4.
#[test]
fn the_status_is_getting_readys_rows_and_its_exit_codes() {
    let models = ui::ModelDownloads { rows: vec![ui::ModelDownload { title: "Parakeet".into(), state: ui::DownloadState::Done, total: 1, done: 1, ..Default::default() }] };
    let row = |key: &str, state| ui::ReadyRow { key: key.into(), title: key.into(), detail: None, symbol: String::new(), state };
    let green = ui::SetupReadiness { rows: vec![row("agent", ui::ReadyState::Ready)] };
    let s = Status::of(&models, &green, true);
    assert_eq!((s.ready(), s.exit_code()), (true, 0));
    // Toby, 5 Nov 09:44: all green, Setup not done: the last step is the user's phrase, which the command can't say.
    let waiting = Status::of(&models, &green, false);
    let last = waiting.rows.last().unwrap();
    assert_eq!((last.key.as_str(), last.state.as_str()), (PHRASE, "needs_user"));
    assert!(last.why.as_deref().unwrap().contains("show me what you can do"), "{last:?}");
    assert_eq!(waiting.exit_code(), 2, "needs the user");
    assert!(waiting.ready_for_phrase() && !waiting.ready());
    let connected = ui::SetupReadiness { rows: vec![row("agent", ui::ReadyState::Working {
        words: ui::SetupReadiness::FIRST_REPLY.into(), progress: None,
    })] };
    let prompt = Status::of(&models, &connected, false);
    assert!(prompt.ready_for_phrase() && !prompt.ready());
    assert_eq!(prompt.exit_code(), 2);
    assert!(!Status::of(&models, &connected, true).ready());
    let choose = ui::SetupReadiness { rows: vec![row("agent", ui::ReadyState::Problem { why: "No agent chosen yet".into(), fix: Some(ui::ReadyFix::Step { title: "Choose…".into(), step: ui::SetupStep::Providers }) })] };
    assert_eq!(Status::of(&models, &choose, false).exit_code(), 2);
    let failed = ui::SetupReadiness { rows: vec![row("agent", ui::ReadyState::Problem { why: "HTTP 500".into(), fix: Some(ui::ReadyFix::Action { title: "Retry".into(), action: Box::new(ui::UiAction::CheckAgent) }) })] };
    assert_eq!(Status::of(&models, &failed, false).exit_code(), 4);
    let working = ui::SetupReadiness { rows: vec![row("voice", ui::ReadyState::Working { words: "Loading…".into(), progress: None })] };
    assert_eq!(Status::of(&models, &working, false).exit_code(), 3, "still on its way");
    // Saved and read back; an old file means Heimdall is not running.
    let dir = tempfile::tempdir().unwrap();
    s.save(dir.path()).unwrap();
    let back = Status::load(dir.path()).unwrap();
    assert_eq!(back, s);
    assert!(back.fresh(back.at_ms + 1000) && !back.fresh(back.at_ms + STALE.as_millis() as u64 + 1));
}

/// Toby, 5 Nov 04:11: `--check` has the Microphone row (no input needs the user) and one Decider row, its download
/// folded into it rather than listed twice.
#[test]
fn the_check_has_the_microphone_row_and_one_decider_row() {
    let models = ui::ModelDownloads { rows: ["Parakeet", "Decider"].iter().map(|t| ui::ModelDownload { title: (*t).into(), state: ui::DownloadState::Downloading, total: 2, done: 1, ..Default::default() }).collect() };
    let row = |key: &str, title: &str, state| ui::ReadyRow { key: key.into(), title: title.into(), detail: None, symbol: String::new(), state };
    let no_mic = ui::ReadyState::Problem { why: "No microphone found".into(), fix: Some(ui::ReadyFix::Step { title: "Choose…".into(), step: ui::SetupStep::Microphone }) };
    let ready = ui::SetupReadiness { rows: vec![row("microphone", "Microphone", no_mic), row("decider", "Decider", ui::ReadyState::Working { words: "Downloading".into(), progress: Some((1, 2)) })] };
    let s = Status::of(&models, &ready, false);
    let keys: Vec<&str> = s.rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["model:parakeet", "microphone", "decider"], "{keys:?}");
    let mic = &s.rows[1];
    assert_eq!((mic.state.as_str(), mic.why.as_deref(), mic.fix.as_deref()), ("needs_user", Some("No microphone found"), Some("Choose…")));
    assert_eq!(s.exit_code(), 2, "no microphone needs the user");
    // Memory search that can't run here is optional: reported, never waited for.
    let memory = ui::SetupReadiness { rows: vec![row("memory", "Memory search", ui::ReadyState::Optional { why: "Needs 6 GB free memory".into(), fix: None })] };
    let done = ui::ModelDownloads { rows: vec![ui::ModelDownload { title: "EmbeddingGemma 2".into(), state: ui::DownloadState::Done, total: 1, done: 1, ..Default::default() }] };
    let m = Status::of(&done, &memory, true);
    assert_eq!((m.rows.len(), m.rows[0].state.as_str(), m.exit_code()), (1, "optional", 0), "{:?}", m.rows);
    // Without a decider row (the personal edition) its download stays listed.
    assert_eq!(Status::of(&models, &ui::SetupReadiness::default(), false).rows.len(), 2);
}

#[test]
fn without_a_running_heimdall_the_command_says_so() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(run(&["--check".into()], dir.path(), |_| None), 1);
    assert_eq!(run(&["--help".into()], dir.path(), |_| None), 0);
    // The plan needs no running app; without a provider it asks the one question (2).
    // The relay-only public edition has nothing to ask and refuses a provider it has not.
    assert_eq!(run(&["--plan".into(), "--defaults".into()], dir.path(), |_| None), if T3_ONLY { 0 } else { 2 });
    assert_eq!(run(&["--plan".into(), "--provider".into(), "local".into()], dir.path(), |_| None), if T3_ONLY { 1 } else { 0 });
    if T3_ONLY { return; }
    let p = plan(&args(&["--provider", "local"]), Some("local"));
    assert!(p.iter().any(|(s, d)| s == "download:engine" && d.contains("17.4 GB")));
    // Optional embeddings and retired public deciders are excluded.
    assert!(!p.iter().any(|(s,_)| matches!(s.as_str(),"download:embeddinggemma2" | "download:decide")));
    assert!(p.iter().any(|(s, d)| s == "download:total" && d == "18.3 GB"), "{p:?}");
}

// ---- public-t3 (t3pub/edition, 28 Nov) ----
/// The relay-only public edition's command offers T3 Code only: every other provider is refused with what to do, `t3`
/// connects T3 Code and sends no provider, and its help names no provider the app lost.
#[test]
fn public_t3_setup_command_offers_only_t3_code() {
    assert_eq!(provider_value("t3".into(), true).unwrap(), "t3");
    assert_eq!(provider_value("claude-code".into(), true).unwrap(), "t3");
    for p in ["codex", "opencode-go", "local"] {
        let e = provider_value(p.into(), true).unwrap_err().to_string();
        assert!(e.contains("T3 Code") && e.contains("custom"), "{e}");
        assert_eq!(provider_value(p.into(), false).unwrap(), p, "the other editions are unchanged");
    }
    // ---- agent install ---- an endpoint of the user's own goes through OpenCode in T3 Code.
    assert_eq!(provider_value("custom".into(), true).unwrap(), "custom");
    assert!(provider_value("t3".into(), false).is_err());
    let c = commands(&Args::default(), Some("t3"));
    assert_eq!(c, vec![Command::T3 { connect: true }]);
    assert!(plan(&Args::default(), Some("t3")).iter().any(|(s, d)| s == "agent" && d.contains("T3 Code") && d.contains("agent account")));
    let h = help(true);
    for (old, new) in HELP_T3_ONLY { assert!(HELP.contains(old) && h.contains(new) && !h.contains(old), "{old}"); }
    for word in ["opencode-go", "local|custom", "browser sign-in", "--custom-kind"] { assert!(!h.contains(word), "{word}"); }
    assert!(h.contains("--provider t3|custom") && h.contains("--custom-url") && h.contains("--verify"), "{h}");
    assert_eq!(help(false), HELP);
}

// ---- agent install (Toby, 4 Dec 22:16: "the agent should also have instructions to run all of the checks") ----

fn green_status(done: bool) -> Status {
    let models = ui::ModelDownloads { rows: ["Parakeet", "Speakers"].iter().map(|t| ui::ModelDownload { title: (*t).into(), state: ui::DownloadState::Done, total: 1, done: 1, ..Default::default() }).collect() };
    let row = |key: &str, title: &str, detail: Option<&str>| ui::ReadyRow { key: key.into(), title: title.into(), detail: detail.map(Into::into), symbol: String::new(), state: ui::ReadyState::Ready };
    let ready = ui::SetupReadiness { rows: vec![row("decider", "Decider", Some("Decider V8 4-bit")), row("voice", "Voice", None), row("agent", "Agent", None)] };
    let mut s = Status::of(&models, &ready, done);
    s.facts = Facts { microphone: Some(true), screen_recording: Some(false), accessibility: Some(true), t3_connected: true, t3_answering: true,
        agent: Some("stub-1 (opencode:heimdall-custom/stub-1)".into()), last_reply_ms: agent::now_ms(), last_reply_words: 8,
        background_model: Some("t3:opencode/heimdall-custom/stub-1".into()), ..Default::default() };
    s
}

/// `--verify`'s checklist: twelve numbered items in the guide's order; a working install passes (optional ones skip),
/// except that editions without attributed playback cannot pass the test turn.
#[test]
fn the_verify_checklist_passes_a_working_install_and_names_each_fix() {
    let probes = Probes { ask: Some(Ok("answered".into())), custom: Some(Ok("stub-1 answered".into())), background: Some(Ok("goals ran on it".into())) };
    let items = verify(Some(&green_status(true)), &probes);
    let keys: Vec<&str> = items.iter().map(|i| i.key).collect();
    assert_eq!(keys, ["running", "microphone", "screen-recording", "accessibility", "t3", "agent", "turn", "custom", "decider", "voice", "background", "models"]);
    assert!(items.iter().enumerate().all(|(i, it)| it.n == i + 1));
    let states: Vec<&str> = items.iter().map(|i| i.state).collect();
    let turn = if crate::edition::RELAY_ONLY { "PASS" } else { "FAIL" };
    assert_eq!(states, ["PASS", "PASS", "SKIP", "PASS", "PASS", "PASS", turn, "PASS", "PASS", "PASS", "PASS", "PASS"], "{items:#?}");
    assert!(items[8].detail.contains("Decider V8 4-bit"), "{items:#?}");
    if crate::edition::RELAY_ONLY {
        assert!(items[9].detail.contains("8 words"), "{items:#?}");
    } else {
        assert_eq!(items[9].detail, "the voice is loaded");
    }
    // Not running: one item, and its fix.
    let none = verify(None, &Probes::default());
    assert_eq!((none.len(), none[0].state, none[0].fix.is_some()), (1, "FAIL", true));
    // A Setup window opened, the microphone refused, no test turn, a fallback: each fails (or skips) with its fix.
    let mut s = green_status(true);
    s.facts.setup_shown = true;
    s.facts.microphone = Some(false);
    let bad = verify(Some(&s), &Probes { background: Some(Err("goals ran on t3:claudeAgent/claude-haiku-5-5 (a fallback)".into())), ..Default::default() });
    let by = |k: &str| bad.iter().find(|i| i.key == k).unwrap().clone();
    assert_eq!((by("running").state, by("microphone").state, by("turn").state, by("custom").state, by("background").state), ("FAIL", "FAIL", "SKIP", "SKIP", "FAIL"));
    assert!(by("running").fix.unwrap().contains("setup_by_agent") && by("background").fix.unwrap().contains("allowed_accounts"));
    // Setup not finished, and a model still downloading.
    let mut unfinished = green_status(false);
    unfinished.rows.retain(|r| r.key != PHRASE);
    unfinished.rows[0].state = "working".into();
    let u = verify(Some(&unfinished), &Probes::default());
    assert_eq!((u[0].state, u.last().unwrap().state), ("FAIL", "FAIL"));
    // Saved and read back with the facts.
    let dir = tempfile::tempdir().unwrap();
    let g = green_status(true);
    g.save(dir.path()).unwrap();
    assert_eq!(Status::load(dir.path()).unwrap().facts, g.facts);
}

/// The background item reads the newest run against the chosen models: on its pick it passes; a run elsewhere is a
/// fallback, and says so.
#[test]
fn the_background_check_tells_a_fallback_from_the_pick() {
    let dir = tempfile::tempdir().unwrap();
    let mut settings = crate::settings::Settings::default();
    settings.background_model = crate::background_model::BackgroundModel { provider: "t3:opencode".into(), id: "heimdall-custom/stub-1".into() };
    settings.save(&dir.path().join("settings.json")).unwrap();
    assert_eq!(background_probe(dir.path(), 0), None, "no run yet");
    std::fs::create_dir_all(dir.path().join("agent")).unwrap();
    let line = |model: &str, at: u64| format!("{}\n", serde_json::json!({"at_ms": at, "job": "goals", "model": model, "outcome": "answered"}));
    std::fs::write(dir.path().join("agent/background-runs.jsonl"), line("t3:opencode/heimdall-custom/stub-1", 10)).unwrap();
    assert_eq!(background_probe(dir.path(), 0), Some(Ok("goals ran on t3:opencode/heimdall-custom/stub-1 and answered".into())));
    assert_eq!(background_probe(dir.path(), 11), None, "only runs since the given time");
    let both = line("t3:opencode/heimdall-custom/stub-1", 10) + &line("t3:claudeAgent/claude-haiku-5-5", 20);
    std::fs::write(dir.path().join("agent/background-runs.jsonl"), both).unwrap();
    let e = background_probe(dir.path(), 0).unwrap().unwrap_err();
    assert!(e.contains("claude-haiku-5-5") && e.contains("fallback"), "{e}");
}

/// The new flags parse; the test turn is the Debug Agent window's own Send; the facts carry the custom model's pick.
#[test]
fn verify_and_microphones_parse_and_the_test_turn_is_a_typed_send() {
    let a = args(&["--verify", "--ask", "--json", "--timeout", "90"]);
    assert_eq!((a.mode, a.ask, a.json, a.timeout), (Mode::Verify, true, true, Some(90)));
    assert_eq!(args(&["--list-microphones"]).mode, Mode::Microphones);
    assert_eq!(actions_for(&Command::Ask { text: ASK.into() }, &Context::default()), vec![ui::UiAction::AgentWindow(ui::AgentWindowAction::Send { text: ASK.into(), steer: false })]);
    let c = Command::CustomConnected { provider: "openai-compatible".into(), instance: Some("opencode".into()), model: Some("heimdall-custom/stub-1".into()) };
    let dir = tempfile::tempdir().unwrap();
    write_request(dir.path(), std::slice::from_ref(&c)).unwrap();
    assert_eq!(take_requests(dir.path()), vec![c]);
}

/// VM run D and review 1205: `--t3 connect` returns only once Heimdall says T3 Code is connected *and* T3 Code has run
/// here (`~/.t3/userdata`, which the own server's connect needs), opening T3 Code once when it never ran; a failed
/// install ends at once in 1 with its words; a status that stays unconnected ends in 2; Heimdall stopping ends in 1.
#[test]
fn t3_connect_waits_until_t3_is_connected_and_has_run() {
    use std::cell::Cell;
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let a = |t: &str| args(&["--t3", "connect", "--timeout", t]);
    let mut s = Status::of(&ui::ModelDownloads::default(), &ui::SetupReadiness::default(), false);
    s.facts.t3_connected = true;
    s.save(dir.path()).unwrap();
    // Connected but T3 Code never ran: opened once, and done when its data folder appears.
    let opened = Cell::new(0);
    let start = || { opened.set(opened.get() + 1); std::fs::create_dir_all(home.path().join(".t3/userdata")).unwrap(); };
    assert_eq!(wait_for_t3(&a("5"), dir.path(), home.path(), &start), None);
    assert_eq!(opened.get(), 1, "T3 Code opened once");
    // Already run: done without opening it.
    assert_eq!(wait_for_t3(&a("5"), dir.path(), home.path(), &|| panic!("opened again")), None);
    // Connected, never run, and opening it does nothing: needs the user after the timeout, not done.
    let never = tempfile::tempdir().unwrap();
    let opened = Cell::new(0);
    assert_eq!(wait_for_t3(&a("1"), dir.path(), never.path(), &|| opened.set(opened.get() + 1)), Some(2));
    assert_eq!(opened.get(), 1, "opened once, not every poll");
    // Not connected: needs the user after the timeout.
    s.facts.t3_connected = false;
    s.save(dir.path()).unwrap();
    let began = std::time::Instant::now();
    assert_eq!(wait_for_t3(&a("1"), dir.path(), home.path(), &|| ()), Some(2));
    assert!(began.elapsed() < Duration::from_secs(5));
    // A failed install since the ask: 1 at once; one from before the ask is ignored.
    s.facts.t3_install_failed = Some((agent::now_ms() + 1000, "no network".into()));
    s.save(dir.path()).unwrap();
    let began = std::time::Instant::now();
    assert_eq!(wait_for_t3(&a("30"), dir.path(), home.path(), &|| ()), Some(1));
    assert!(began.elapsed() < Duration::from_secs(5), "no wait for the timeout");
    s.facts.t3_install_failed = Some((1, "an old failure".into()));
    s.save(dir.path()).unwrap();
    assert_eq!(wait_for_t3(&a("1"), dir.path(), home.path(), &|| ()), Some(2));
    // Heimdall stops during the wait (its status goes stale after T3 Code was opened): 1 at once.
    s.facts.t3_install_failed = None;
    s.facts.t3_connected = true;
    s.save(dir.path()).unwrap();
    let mut gone = s.clone();
    gone.at_ms = agent::now_ms() - STALE.as_millis() as u64 - 1000;
    let stops = || gone.save(dir.path()).unwrap();
    let began = std::time::Instant::now();
    assert_eq!(wait_for_t3(&a("30"), dir.path(), never.path(), &stops), Some(1));
    assert!(began.elapsed() < Duration::from_secs(5), "no wait for the timeout");
    // A stale status from the start (`run` refuses earlier; here too): 1, not 2.
    s.at_ms = agent::now_ms() - STALE.as_millis() as u64 - 1000;
    s.save(dir.path()).unwrap();
    assert_eq!(wait_for_t3(&a("1"), dir.path(), home.path(), &|| ()), Some(1));
}

#[test]
fn setup_1213_verify_rejects_newer_unrelated_and_legacy_receipts() {
    let mut facts: Facts = serde_json::from_str(r#"{"last_reply_ms":101,"last_reply_words":3}"#).unwrap();
    assert!(!answered_probe(&facts, "setup-a", 100));
    facts.last_verify_id = Some("setup-b".into());
    assert!(!answered_probe(&facts, "setup-b", 100));
    facts.last_verify_ms = 101;
    facts.last_verify_words = 3;
    assert!(!answered_probe(&facts, "setup-a", 100));
    assert!(answered_probe(&facts, "setup-b", 100));
    assert!(!answered_probe(&facts, "setup-b", 102));
    facts.last_verify_words = 0;
    assert!(!answered_probe(&facts, "setup-b", 100));
}

#[test]
fn setup_1213_verification_preserves_delivery_id_without_a_second_window_send() {
    let dir = tempfile::tempdir().unwrap();
    let command = Command::VerifyTurn { id: format!("setup-{}", uuid::Uuid::new_v4()) };
    write_request(dir.path(), std::slice::from_ref(&command)).unwrap();
    assert!(actions_for(&command, &Context::default()).is_empty());
    assert_eq!(take_requests(dir.path()), vec![command]);
}
