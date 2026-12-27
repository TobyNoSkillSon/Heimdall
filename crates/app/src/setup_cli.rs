//! `Heimdall setup` (docs/setup.md, "Heimdall setup: setup from a coding agent"): a coding agent sets Heimdall up end
//! to end. The command never changes settings itself: it writes a request into `<data>/setup/requests/`, and the
//! running app turns each choice into the Setup window's own actions (`actions_for`, `Pipeline::setup_requests_tick`).
//! `--check` reads `<data>/setup/status.json`, which the app keeps current with Getting ready's rows (setup_ready.rs):
//! the window and the command share one set of actions and one set of checks.
//!
//! A key comes from an environment variable the agent names (`--custom-key-env`); it is checked and kept by this
//! process as the window keeps it, and never written to a request or printed.
use anyhow::{bail, Context as _, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// ---- custom1204 ---- `--provider custom`: in Heimdall T3 the endpoint goes to OpenCode in T3 Code as the Custom
/// Provider panel sends it (`custom_opencode::connect`: models listed and tested, the Keychain, OpenCode's settings,
/// T3's OpenCode instance), so an agent's setup reaches the same place as a paste (found 4 Dec 21:45: this kept only
/// the Keychain items, and neither OpenCode nor T3 heard of the endpoint). Other editions verify and keep it.
/// The T3 instance the endpoint now runs through (Heimdall T3: OpenCode's), for the app to add to the allowed accounts.
pub fn connect_custom(kind: &str, url: &str, key: &str, env: &crate::custom_opencode::Env, host: &dyn crate::custom_opencode::Host) -> Result<Option<crate::custom_opencode::Connected>, String> {
    if crate::custom_opencode::routes(kind) {
        let done = crate::custom_opencode::connect(env, url, key, host)?;
        for l in &done.lines { eprintln!("{l}"); }
        return Ok(Some(done));
    }
    crate::api_providers::verify_and_save_endpoint(kind, url, key).map(|_| None)
}

// ---- the status the app keeps ----

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// When the app wrote it (ms since the epoch): a file older than `STALE` means Heimdall is not running.
    pub at_ms: u64,
    /// The first Setup's Start was pressed.
    pub done: bool,
    pub rows: Vec<StatusRow>,
    /// ---- agent install ---- The rest of what `--verify` reads (`facts`).
    #[serde(default)]
    pub facts: Facts,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusRow {
    pub key: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// `ready`, `working`, `needs_user`, `failed`, or `optional` (can't run here now and not needed to start).
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The fix the window offers ("Retry", "Sign In…").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

/// The app rewrites the status every `HEARTBEAT`; one older than this is from an app no longer running.
pub const STALE: Duration = Duration::from_secs(30);
pub const HEARTBEAT: Duration = Duration::from_secs(10);

/// The status row of Setup's last step, the phrase the user says.
pub const PHRASE: &str = "phrase";

fn setup_dir(data: &Path) -> PathBuf {
    data.join("setup")
}

impl Status {
    /// Getting ready's rows as the command reports them: a red row whose fix is a step of Setup needs the user; one
    /// whose fix is an action (Retry) failed.
    pub fn of(models: &ui::ModelDownloads, ready: &ui::SetupReadiness, done: bool) -> Status {
        // The decider has its own row (its download, then its load): its model row gives way to it.
        let decider_row = ready.rows.iter().any(|r| r.key == "decider");
        let memory_row = ready.rows.iter().any(|r| r.key == "memory");
        let mut rows: Vec<StatusRow> = models.rows.iter().filter(|r| !(decider_row && r.title == "Decider") && !(memory_row && r.title == "EmbeddingGemma 2")).map(|r| {
            let (state, why) = match &r.state {
                ui::DownloadState::Done => ("ready", None),
                ui::DownloadState::Waiting | ui::DownloadState::Downloading => ("working", Some(format!("{} of {} bytes", r.done, r.total))),
                ui::DownloadState::Failed(why) => ("failed", Some(why.clone())),
            };
            StatusRow { key: format!("model:{}", r.title.to_lowercase().replace(' ', "-")), title: r.title.clone(), detail: r.detail.clone(), state: state.into(), why,
                fix: matches!(r.state, ui::DownloadState::Failed(_)).then(|| "Retry".into()) }
        }).collect();
        rows.extend(ready.rows.iter().map(|r| {
            let (state, why, fix) = match &r.state {
                ui::ReadyState::Ready => ("ready", None, None),
                // Not needed to start: `--check` and `--wait` don't wait for it.
                ui::ReadyState::Optional { why, fix } => ("optional", Some(why.clone()), fix.as_ref().map(|f| f.title().to_string())),
                ui::ReadyState::Working { words, .. } | ui::ReadyState::Blocked { words } => ("working", Some(words.clone()), None),
                ui::ReadyState::Problem { why, fix: Some(f @ ui::ReadyFix::Step { .. }) } => ("needs_user", Some(why.clone()), Some(f.title().to_string())),
                ui::ReadyState::Problem { why, fix } => ("failed", Some(why.clone()), fix.as_ref().map(|f| f.title().to_string())),
            };
            StatusRow { key: r.key.clone(), title: r.title.clone(), detail: r.detail.clone(), state: state.into(), why, fix }
        }));
        // Setup's last step is the user's to say (Toby, 5 Nov 09:44): once every row is green, it needs them.
        let rest = Status { at_ms: 0, done, rows: rows.clone(), facts: Facts::default() };
        if !done && rest.ready_for_phrase() {
            let phrase = format!("the user says \u{201c}{}, show me what you can do\u{201d} on Getting ready", ui::identity::current().name);
            rows.push(StatusRow { key: PHRASE.into(), title: "Your words".into(), detail: None, state: "needs_user".into(), why: Some(phrase), fix: None });
        }
        Status { at_ms: agent::now_ms(), done, rows, facts: Facts::default() }
    }

    /// Every row green but the last step's phrase, which only the user can say.
    pub fn ready_for_phrase(&self) -> bool {
        let rows: Vec<&StatusRow> = self.rows.iter().filter(|r| r.key != PHRASE).collect();
        !rows.is_empty() && rows.iter().all(|r| r.state == "ready" || r.state == "optional"
            || (r.key == "agent" && r.state == "working" && r.why.as_deref() == Some(ui::SetupReadiness::FIRST_REPLY)))
    }

    pub fn save(&self, data: &Path) -> Result<()> {
        let dir = setup_dir(data);
        std::fs::create_dir_all(&dir)?;
        let temp = dir.join("status.json.tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&temp, dir.join("status.json"))?;
        Ok(())
    }

    pub fn load(data: &Path) -> Option<Status> {
        serde_json::from_slice(&std::fs::read(setup_dir(data).join("status.json")).ok()?).ok()
    }

    pub fn fresh(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.at_ms) < STALE.as_millis() as u64
    }

    /// Every row green (and some rows at all).
    pub fn ready(&self) -> bool {
        !self.rows.is_empty() && self.rows.iter().all(|r| r.state == "ready" || r.state == "optional")
    }

    /// The command's exit code for this status: 0 ready, 2 the user is needed, 4 a provider failed, 1 still working.
    pub fn exit_code(&self) -> i32 {
        if self.ready() { return 0; }
        if self.rows.iter().any(|r| r.state == "needs_user") { return 2; }
        if self.rows.iter().any(|r| r.key == "agent" && r.state == "failed") { return 4; }
        if self.rows.iter().any(|r| r.state == "failed") { return 1; }
        3
    }
}

// ---- agent install: what `--verify` reads (Toby, 4 Dec 22:16: "the agent should also have instructions to run all
// of the checks: whether it actually works, whether everything is correct") ----

static SETUP_SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The last T3 Code install's failure (when, the words); cleared when an install starts or succeeds.
static T3_INSTALL_FAILED: std::sync::Mutex<Option<(u64, String)>> = std::sync::Mutex::new(None);

/// The app's T3 Code install ended (`Some(words)`: failed) or started again (`None`), for `--t3 connect`'s wait.
pub fn note_t3_install(failed: Option<String>) {
    *T3_INSTALL_FAILED.lock().unwrap_or_else(|e| e.into_inner()) = failed.map(|w| (agent::now_ms(), w));
}
/// A Setup window was asked for since launch (the pipeline's `ShowSetup*`).
pub fn note_setup_shown() { SETUP_SHOWN.store(true, std::sync::atomic::Ordering::Release) }

/// The facts the app adds to the status for `--verify` (each heartbeat).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Facts {
    /// A Setup window was asked for since launch.
    pub setup_shown: bool,
    /// macOS's answers, read by the app (the command's own process would read its terminal's).
    pub microphone: Option<bool>,
    pub screen_recording: Option<bool>,
    pub accessibility: Option<bool>,
    /// T3 Code found, new enough and Connect given; and its catalog arrived (it answers).
    pub t3_connected: bool,
    pub t3_answering: bool,
    /// The last T3 Code install failed: when (ms since the epoch) and why. Review 1205: a failed install never
    /// reached the status, so `--t3 connect` waited its whole timeout in silence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub t3_install_failed: Option<(u64, String)>,
    /// What the main agent runs on ("<model> (<account>:<model id>)"), or why not.
    pub agent: Option<String>,
    pub agent_problem: Option<String>,
    /// When the last attributed reply finished playback (ms since the epoch) and its word count.
    pub last_reply_ms: u64,
    pub last_reply_words: u64,
    /// The latest installer playback stays intact across ordinary replies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_verify_id: Option<String>,
    pub last_verify_ms: u64,
    pub last_verify_words: u64,
    /// Background Tasks ▸ Model ("t3:opencode/heimdall-custom/m"), none chosen: None.
    pub background_model: Option<String>,
}

/// The app's facts now (`pipeline::setup_ready`); `agent`: `setup_ready::agent_target`'s answer.
pub fn facts(agent: Result<String, String>, t3_connected: bool, t3_answering: bool, background_model: Option<String>) -> Facts {
    let perms = if cfg!(test) { vec![] } else { ui::permissions::status() };
    let state = |p: ui::Permission| perms.iter().find(|(q, _)| *q == p).map(|(_, s)| *s == ui::PermissionState::Granted);
    Facts {
        setup_shown: SETUP_SHOWN.load(std::sync::atomic::Ordering::Acquire),
        microphone: state(ui::Permission::Microphone),
        screen_recording: state(ui::Permission::ScreenRecording),
        accessibility: state(ui::Permission::Accessibility),
        t3_connected, t3_answering, agent: agent.clone().ok(), agent_problem: agent.err(),
        t3_install_failed: T3_INSTALL_FAILED.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        background_model,
        ..Default::default()
    }
}

/// One line of `--verify`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Item {
    pub n: usize,
    pub key: &'static str,
    /// PASS, FAIL or SKIP (optional, or nothing to check).
    pub state: &'static str,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

/// What `--verify` measured outside the status: the test turn (`--ask`: `Some(answered within the wait)`), the custom
/// endpoint's probe (`None`: none connected), the last background run against the picks (`None`: none to judge).
#[derive(Clone, Debug, Default)]
pub struct Probes {
    pub ask: Option<Result<String, String>>,
    pub custom: Option<Result<String, String>>,
    pub background: Option<Result<String, String>>,
}

/// The checklist, in docs/install-by-agent.md's order. `status`: the app's, fresh; `None`: Heimdall is not running.
pub fn verify(status: Option<&Status>, probes: &Probes) -> Vec<Item> {
    let mut items = vec![];
    let mut push = |key: &'static str, state: &'static str, detail: String, fix: Option<&str>| {
        let n = items.len() + 1;
        items.push(Item { n, key, state, detail, fix: (state == "FAIL").then(|| fix.unwrap_or("").to_owned()).filter(|f| !f.is_empty()) });
    };
    let Some(s) = status else {
        push("running", "FAIL", "Heimdall isn't running".into(), Some("open \"/Applications/Heimdall Alpha.app\" and run this again"));
        return items;
    };
    let f = &s.facts;
    let row = |key: &str| s.rows.iter().find(|r| r.key == key);
    let words = |r: &StatusRow| [r.why.clone(), r.fix.clone().map(|f| format!("fix: {f}"))].into_iter().flatten().collect::<Vec<_>>().join(" \u{b7} ");
    match (s.done, f.setup_shown) {
        (true, false) => push("running", "PASS", "Heimdall is running; no Setup window was opened".into(), None),
        (true, true) => push("running", "FAIL", "Heimdall is running, but a Setup window was opened since launch".into(), Some("the settings did not count as a finished Setup: check \"setup_by_agent\": true in <home>/.heimdall/settings.json and that home.json names the home folder")),
        (false, _) => push("running", "FAIL", "Heimdall is running, but Setup is not finished".into(), Some("write \"setup_by_agent\": true into <home>/.heimdall/settings.json before the first launch, or finish Setup in its window")),
    }
    let perm = |granted: Option<bool>| match granted { Some(true) => "PASS", _ => "FAIL" };
    push("microphone", perm(f.microphone), format!("microphone access {}", if f.microphone == Some(true) { "granted" } else { "not granted" }),
        Some("the user clicks Allow on the microphone prompt, or turns on Heimdall Alpha in System Settings > Privacy & Security > Microphone"));
    for (key, granted, pane) in [("screen-recording", f.screen_recording, "Screen Recording"), ("accessibility", f.accessibility, "Accessibility")] {
        if granted == Some(true) { push(key, "PASS", format!("{pane} granted"), None) } else { push(key, "SKIP", format!("{pane} not granted (optional: Heimdall then neither sees the screen nor acts in apps)"), None) }
    }
    match (f.t3_connected, f.t3_answering) {
        (true, true) => push("t3", "PASS", "T3 Code connected and answering".into(), None),
        (true, false) => push("t3", "FAIL", "T3 Code connected but not answering".into(), Some("open -a \"T3 Code\" and wait a few seconds")),
        (false, _) => push("t3", "FAIL", "T3 Code isn't connected".into(), Some("run \"$H\" setup --t3 connect --json (installs T3 Code if missing), then open -a \"T3 Code\"")),
    }
    let no_agent_fix = "sign in to an agent in T3 Code (open -a \"T3 Code\"), or connect your own server: \"$H\" setup --provider custom --custom-url URL";
    match (&f.agent, row("agent")) {
        (Some(on), Some(r)) if r.state == "ready" => push("agent", "PASS", format!("the agent runs on {on}"), None),
        (Some(on), r) => push("agent", "FAIL", format!("the agent would run on {on}, but {}", r.map(words).filter(|w| !w.is_empty()).unwrap_or_else(|| "its thread has not started".into())), Some(no_agent_fix)),
        (None, _) => push("agent", "FAIL", f.agent_problem.clone().unwrap_or_else(|| "no agent model".into()), Some(no_agent_fix)),
    }
    match &probes.ask {
        Some(Ok(_)) if !crate::edition::RELAY_ONLY => push("turn", "FAIL", UNVERIFIED_TURN.into(), None),
        Some(Ok(d)) => push("turn", "PASS", d.clone(), None),
        Some(Err(d)) => push("turn", "FAIL", d.clone(), Some("look at the agent's thread in T3 Code (Heimdall's menu > Debug Agent) and <home>/.heimdall/logs/heimdall.log")),
        None => push("turn", "SKIP", "no test turn (run with --ask)".into(), None),
    }
    match &probes.custom {
        Some(Ok(d)) => push("custom", "PASS", d.clone(), None),
        Some(Err(d)) => push("custom", "FAIL", d.clone(), Some("is the server running and is the URL right? Connect it again: \"$H\" setup --provider custom --custom-url URL")),
        None => push("custom", "SKIP", "no custom endpoint connected".into(), None),
    }
    match row("decider") {
        Some(r) if r.state == "ready" => push("decider", "PASS", format!("{} downloaded and loaded", r.detail.clone().unwrap_or_else(|| r.title.clone())), None),
        Some(r) => push("decider", "FAIL", format!("{}: {}", r.title, words(r)), Some("wait for the download (\"$H\" setup --wait), then check the log for \"decider:\" lines")),
        None => push("decider", "FAIL", "no decider row yet".into(), Some("wait for the downloads: \"$H\" setup --wait")),
    }
    let voice_ready = row("voice").is_some_and(|r| r.state == "ready");
    match (voice_ready, f.last_reply_ms) {
        (true, 0) => push("voice", "PASS", "the voice is loaded".into(), None),
        (true, _) if !crate::edition::RELAY_ONLY => push("voice", "PASS", "the voice is loaded".into(), None),
        (true, at) => push("voice", "PASS", format!("the voice is loaded; the last verified playback ({} words) finished {} s ago", f.last_reply_words, agent::now_ms().saturating_sub(at) / 1000), None),
        (false, _) => push("voice", "FAIL", row("voice").map_or_else(|| "no voice row yet".into(), words), Some("check Speak Replies is on in Heimdall's menu; the voice loads after its download")),
    }
    match &probes.background {
        Some(Ok(d)) => push("background", "PASS", d.clone(), None),
        Some(Err(d)) => push("background", "FAIL", d.clone(), Some("the chosen model could not run, so the job moved or paused: check that its account is in allowed_accounts and signed in, then look for \"Background tasks\" in the log")),
        None => push("background", "SKIP", if f.background_model.is_some() { "no background job has run yet".into() } else { "no background model chosen".into() }, None),
    }
    let models: Vec<&StatusRow> = s.rows.iter().filter(|r| r.key.starts_with("model:")).collect();
    let waiting: Vec<String> = models.iter().filter(|r| r.state != "ready").map(|r| format!("{} {}", r.title, r.state)).collect();
    if !models.is_empty() && waiting.is_empty() { push("models", "PASS", format!("{} model downloads finished, each SHA-256 checked", models.len()), None) }
    else { push("models", "FAIL", if waiting.is_empty() { "no model rows yet".into() } else { waiting.join(", ") }, Some("wait: \"$H\" setup --wait; a failed row retries by itself")) }
    items
}

/// The background item: the newest run in `<data>/agent/background-runs.jsonl` against the chosen models (Background
/// Tasks ▸ Model and each task's own), from the settings. `None`: no model chosen, or no run since `since_ms`.
pub fn background_probe(data: &Path, since_ms: u64) -> Option<Result<String, String>> {
    let s = crate::settings::Settings::load(&data.join("settings.json")).ok()?;
    let mut picks: Vec<(String, String)> = s.task_models.iter().map(|m| (m.provider.clone(), m.id.clone())).collect();
    if !s.background_model.is_none() { picks.push((s.background_model.provider.clone(), s.background_model.id.clone())); }
    if picks.is_empty() { return None }
    let runs = std::fs::read_to_string(data.join("agent/background-runs.jsonl")).ok()?;
    let last = runs.lines().rev().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()).find(|v| v["at_ms"].as_u64().is_some_and(|t| t >= since_ms))?;
    // A T3 run's model is "t3:<instance>/<model>" (`background_t3`); another backend's is its model id alone.
    let (job, ran, outcome) = (last["job"].as_str().unwrap_or("?"), last["model"].as_str().unwrap_or(""), last["outcome"].as_str().unwrap_or("?"));
    let default_t3 = format!("{}{}", ui::T3_PROVIDER_PREFIX, crate::background_fallback::CLAUDE_ACCOUNTS[0]);
    let full = |p: &str, m: &str| format!("{}/{m}", if p == ui::T3_PROVIDER_PREFIX { default_t3.as_str() } else { p });
    let ran_full = ran.strip_prefix("t3:/").map_or(ran.to_owned(), |rest| format!("{default_t3}/{rest}"));
    if !picks.iter().any(|(p, m)| full(p, m) == ran_full || (!p.starts_with(ui::T3_PROVIDER_PREFIX) && m == ran)) {
        let chosen = picks.iter().map(|(p, m)| full(p, m)).collect::<Vec<_>>().join(", ");
        return Some(Err(format!("{job} ran on {ran}, not on the chosen {chosen} (a fallback)")));
    }
    if outcome != "answered" { return Some(Err(format!("{job} ran on {ran} but {outcome}"))) }
    Some(Ok(format!("{job} ran on {ran} and answered")))
}

const UNVERIFIED_TURN: &str = "test turn requested, but this edition cannot verify playback for that turn";

pub(crate) fn answered_probe(facts: &Facts, id: &str, asked: u64) -> bool {
    !id.is_empty() && facts.last_verify_id.as_deref() == Some(id)
        && facts.last_verify_ms >= asked && facts.last_verify_ms != 0 && facts.last_verify_words > 0
}

/// Keep the installer delivery id through the typed turn without putting it in the prompt.
pub(crate) fn send_verification(tools: &crate::bridge::Tools, id: &str) -> Result<()> {
    anyhow::ensure!(id.strip_prefix("setup-").and_then(|s| uuid::Uuid::parse_str(s).ok()).is_some(),
        "invalid verification delivery id");
    tools.send_typed(ASK.into(), false, id.to_owned())
}

fn run_verify(a: &Args, data: &Path) -> i32 {
    let now = agent::now_ms();
    let fresh = |s: &Status| s.fresh(agent::now_ms());
    let mut probes = Probes { custom: crate::custom_opencode::probe_saved(&heimdall_home::Env::current().user_home), ..Default::default() };
    if a.ask && Status::load(data).is_some_and(|s| fresh(&s)) {
        let asked = agent::now_ms();
        let id = format!("setup-{}", uuid::Uuid::new_v4());
        // Preserve the audible window test even where playback cannot be attributed.
        let command = if crate::edition::RELAY_ONLY { Command::VerifyTurn { id: id.clone() } }
            else { Command::Ask { text: ASK.into() } };
        probes.ask = Some(match write_request(data, &[command]) {
            Err(e) => Err(format!("the test turn was not sent: {e:#}")),
            Ok(_) if !crate::edition::RELAY_ONLY => Err(UNVERIFIED_TURN.into()),
            Ok(_) => {
                let until = std::time::Instant::now() + Duration::from_secs(a.timeout.unwrap_or(120));
                loop {
                    let s = Status::load(data).filter(|s| fresh(s));
                    match s {
                        None => break Err("Heimdall stopped running during the test turn".into()),
                        Some(s) if answered_probe(&s.facts, &id, asked) => break Ok(format!("the test turn was answered and spoken ({} words) in {} s", s.facts.last_verify_words, (s.facts.last_verify_ms - asked) / 1000)),
                        Some(_) if std::time::Instant::now() >= until => break Err(format!("no spoken answer within {} s", a.timeout.unwrap_or(120))),
                        Some(_) => std::thread::sleep(Duration::from_secs(2)),
                    }
                }
            }
        });
    } else if a.ask {
        // Review 4 Dec: never skipped in silence; the turn item says why no test turn went out.
        probes.ask = Some(Err("Heimdall isn't running, so no test turn was sent".into()));
    }
    probes.background = background_probe(data, now.saturating_sub(24 * 3_600_000));
    let status = Status::load(data).filter(|s| fresh(s));
    let items = verify(status.as_ref(), &probes);
    for i in &items {
        if a.json { println!("{}", serde_json::to_string(i).unwrap_or_default()); continue; }
        println!("{} {} {}: {}", i.state, i.n, i.key, i.detail);
        if let Some(f) = &i.fix { println!("    fix: {f}"); }
    }
    if items.iter().any(|i| i.state == "FAIL") { 1 } else { 0 }
}
/// The test turn `--verify --ask` sends.
pub const ASK: &str = "Self-check from the installer: reply with one short sentence.";

fn list_microphones(json: bool) -> i32 {
    let devices = capture::input_devices();
    if devices.is_empty() { out(json, "microphones", "failed", "no input device found"); return 1; }
    for d in devices {
        if json { println!("{}", serde_json::json!({"uid": d.uid, "name": d.name, "default": d.default})); }
        else { println!("{}{} (uid {})", d.name, if d.default { " [default]" } else { "" }, d.uid); }
    }
    0
}

// ---- the requests the command sends ----

/// One choice, as the command sends it. The app turns each into the window's actions (`actions_for`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "kebab-case")]
pub enum Command {
    Provider { provider: String },
    /// A custom server this process already verified and kept: the app's hub takes it up. ---- custom1204 allow ----
    /// `instance`: the T3 instance it runs through, which joins the allowed accounts (the user's choice).
    CustomConnected {
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instance: Option<String>,
        /// ---- agent install ---- The model its test answered on (`heimdall-custom/<model>`): the agent and Background
        /// Tasks take it where nothing is chosen (`UiAction::AdoptCustomModel`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// ---- agent install ---- `--verify --ask`: one typed turn to the agent, as the Debug Agent window sends it.
    Ask { text: String },
    /// A fixed prompt with a caller-chosen delivery id, never included in the spoken prompt.
    VerifyTurn { id: String },
    DeciderPrecision { precision: String },
    Voice { name: String },
    UserName { name: String },
    Name { name: String },
    Mark { mark: String },
    Home { path: PathBuf },
    T3 { connect: bool },
    Harnesses { set: bool },
    Vella,
    Arsenal,
    OpenPermissions,
    Wizard,
    Finish,
}

pub fn write_request(data: &Path, commands: &[Command]) -> Result<PathBuf> {
    let dir = setup_dir(data).join("requests");
    std::fs::create_dir_all(&dir)?;
    let name = format!("{}-{}.json", agent::now_ms(), std::process::id());
    let temp = dir.join(format!(".{name}"));
    std::fs::write(&temp, serde_json::to_vec_pretty(commands)?)?;
    let path = dir.join(name);
    std::fs::rename(&temp, &path)?;
    Ok(path)
}

/// The requests waiting, oldest first; each file is removed as it is read (one that does not parse too, logged).
pub fn take_requests(data: &Path) -> Vec<Command> {
    let dir = setup_dir(data).join("requests");
    let Ok(entries) = std::fs::read_dir(&dir) else { return vec![] };
    let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")
        && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))).collect();
    files.sort();
    let mut commands = vec![];
    for f in files {
        match std::fs::read(&f).ok().and_then(|b| serde_json::from_slice::<Vec<Command>>(&b).ok()) {
            Some(c) => commands.extend(c),
            None => crate::diagnostics::line("setup", &format!("request {} not understood; dropped", f.display())),
        }
        let _ = std::fs::remove_file(&f);
    }
    commands
}

/// What the app knows when it applies a command.
#[derive(Clone, Debug, Default)]
pub struct Context {
    pub t3_ready: bool,
    pub t3_connected: bool,
    /// This Mac's model to download: (id, quant), when its weights are not here.
    pub engine_download: Option<(String, String)>,
    pub arsenal_found: bool,
}

/// One command as the Setup window's actions, in the order the window would send them.
pub fn actions_for(c: &Command, ctx: &Context) -> Vec<ui::UiAction> {
    use ui::UiAction as A;
    match c {
        Command::Provider { provider } => match provider.as_str() {
            "claude-code" => {
                let mut v = vec![A::ClaudeViaT3];
                if !ctx.t3_ready { v.push(A::InstallT3) } else if !ctx.t3_connected { v.push(A::ConnectT3) }
                v
            }
            "codex" => vec![A::StartProviderLogin { provider: agent::provider::CHATGPT.into() }],
            "opencode-go" => vec![A::StartProviderLogin { provider: agent::provider::OPENCODE_GO.into() }],
            "local" => {
                let mut v = vec![A::SetEngine(true)];
                if let Some((id, quant)) = &ctx.engine_download { v.push(A::DownloadEngineModel { id: id.clone(), quant: quant.clone(), then_select: true }) }
                v
            }
            _ => vec![],
        },
        Command::CustomConnected { .. } | Command::VerifyTurn { .. } => vec![],
        Command::Ask { text } => vec![A::AgentWindow(ui::AgentWindowAction::Send { text: text.clone(), steer: false })],
        Command::DeciderPrecision { precision } => vec![A::SetDeciderPrecision(precision.clone()), A::StartModelDownloads],
        Command::Voice { name } => vec![A::SpeechVoice(ui::speech_voice::SpeechVoiceAction::SetPreset(name.clone()))],
        Command::UserName { name } => vec![A::Identity(ui::identity::IdentityAction::SetUserName(name.clone()))],
        Command::Name { name } => vec![A::Identity(ui::identity::IdentityAction::SetName(name.clone()))],
        Command::Mark { mark } => {
            let icon = if mark == "helmet" { ui::identity::Icon::Helmet } else { ui::identity::Icon::Symbol { name: mark.clone() } };
            let mut v = vec![A::Identity(ui::identity::IdentityAction::SetIcon(icon.clone()))];
            // Its persona, as the window's mark click brings it; a --name or --voice given comes after and wins.
            if let Some((name, voice)) = ui::identity::persona(&icon) {
                v.push(A::Identity(ui::identity::IdentityAction::SetName(name.into())));
                v.push(A::SpeechVoice(ui::speech_voice::SpeechVoiceAction::SetPreset(voice.into())));
            }
            v
        }
        Command::Home { path } => vec![A::ChooseHome(path.clone()), A::ConfirmHomeMove],
        Command::T3 { connect: true } => if ctx.t3_ready { if ctx.t3_connected { vec![] } else { vec![A::ConnectT3] } } else { vec![A::InstallT3] },
        Command::T3 { connect: false } => vec![],
        Command::Harnesses { set } => vec![A::SetHarnessAutonomy(*set)],
        Command::Vella => vec![A::InstallVella],
        Command::Arsenal if T3_ONLY => vec![], // public-t3: nothing would use it (no step in the window either)
        Command::Arsenal => if ctx.arsenal_found { vec![A::SetArsenal(true)] } else { vec![A::InstallArsenal] },
        Command::OpenPermissions => vec![A::SetupAllowed, A::RequestSystemAudio],
        Command::Wizard => vec![],
        Command::Finish => vec![A::SetupDone],
    }
}

/// One action as a click: through the menu's own callback (its intent latch included), as the `settings` tool does.
pub fn send(tools: &crate::bridge::Tools, action: ui::UiAction) {
    match tools.mcp_actions.menu.lock().unwrap().clone() {
        Some(menu) => menu(action),
        None => crate::diagnostics::line("setup", "the menu is not running; a Heimdall setup choice was not applied"),
    }
}

// ---- the command ----

/// Parsed flags.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Args {
    pub mode: Mode,
    pub json: bool,
    pub defaults: bool,
    pub provider: Option<String>,
    pub custom_url: Option<String>,
    pub custom_kind: Option<String>,
    pub custom_key_env: Option<String>,
    pub precision: Option<String>,
    pub voice: Option<String>,
    pub user_name: Option<String>,
    pub name: Option<String>,
    pub mark: Option<String>,
    pub home: Option<PathBuf>,
    pub t3: Option<bool>,
    pub harnesses: Option<bool>,
    pub vella: bool,
    pub arsenal: bool,
    pub open_permissions: bool,
    pub finish: bool,
    pub timeout: Option<u64>,
    /// `--verify --ask`: send a test turn and wait for its spoken answer.
    pub ask: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Apply,
    Help,
    Plan,
    Check,
    Wait,
    Wizard,
    /// ---- agent install ---- `--verify`: the numbered self-check (`verify`).
    Verify,
    /// `--list-microphones`: the inputs the `microphone` setting can name.
    Microphones,
}

// ---- public-t3 (t3pub/edition, 28 Nov) ----
/// The relay-only public edition's command: the agent runs in T3 Code, so there is no provider to choose. `t3` is its
/// only `--provider` (`claude-code`, alpha.2's word for the T3 relay, means the same); nothing is asked.
pub const T3_ONLY: bool = crate::edition::PUBLIC && crate::edition::RELAY_ONLY;
/// `--provider`'s value as the command uses it: checked against the edition's list, `claude-code` read as `t3` there.
pub fn provider_value(p: String, t3_only: bool) -> Result<String> {
    if t3_only {
        if matches!(p.as_str(), "t3" | "claude-code") { return Ok("t3".into()) }
        // ---- agent install ---- an endpoint of the user's own, through OpenCode in T3 Code (docs/custom-provider.md).
        if p == "custom" { return Ok(p) }
        bail!("--provider is t3 (an agent account signed in to T3 Code) or custom (your own OpenAI-compatible server, with --custom-url)")
    }
    if !PROVIDERS.contains(&p.as_str()) { bail!("--provider is one of {}", PROVIDERS.join(", ")) }
    Ok(p)
}
/// `setup --help` as this edition answers it (`HELP`, less the providers the relay-only public edition has not).
pub fn help(t3_only: bool) -> String {
    if !t3_only { return HELP.into() }
    let mut h = HELP.to_owned();
    for (old, new) in HELP_T3_ONLY { h = h.replacen(old, new, 1); }
    h
}
const HELP_T3_ONLY: [(&str, &str); 5] = [
    ("  --vella add|skip  --arsenal add|skip", "  --vella add|skip"),
    ("--provider claude-code|codex|opencode-go|local|custom  --custom-url URL  --custom-kind openai|anthropic\n  --custom-key-env VAR (the variable's NAME; never a key)  --decider-precision", "--provider t3|custom (t3: the agent runs in T3 Code; custom: your own OpenAI-compatible server through OpenCode\n  in T3 Code)  --custom-url URL  --custom-key-env VAR (the variable's NAME; never a key)  --decider-precision"),
    ("ask the user one question only if --defaults can't pick the provider (exit 2 says so). Run --plan", "Heimdall's agent runs in T3 Code, with an agent account the user signs in to there (Claude Code, Codex, Grok or\nAntigravity); without one, Heimdall listens and nobody answers. Run --plan"),
    ("Privacy &\nSecurity; a browser sign-in). Then", "Privacy &\nSecurity; a sign-in in T3 Code). Then"),
    ("(exit 0 all green, 2 needs the user, 4 agent failed)", "(exit 0 all green, 2 needs the user, 4 agent failed; the agent row is optional without an account)"),
];
// ---- end public-t3 ----
pub const PROVIDERS: [&str; 5] = ["claude-code", "codex", "opencode-go", "local", "custom"];
pub const MARKS: [&str; 12] = ["helmet", "sparkle", "leaf", "moon.stars", "bird", "cat", "hare", "flame", "bolt", "crown", "eye", "atom"];

pub fn parse(args: &[String]) -> Result<Args> {
    let mut a = Args::default();
    let mut it = args.iter();
    let value = |it: &mut std::slice::Iter<String>, flag: &str| it.next().cloned().with_context(|| format!("{flag} needs a value"));
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--help" | "-h" => a.mode = Mode::Help,
            "--plan" => a.mode = Mode::Plan,
            "--check" => a.mode = Mode::Check,
            "--wait" => a.mode = Mode::Wait,
            "--wizard" => a.mode = Mode::Wizard,
            "--verify" => a.mode = Mode::Verify,
            "--list-microphones" => a.mode = Mode::Microphones,
            "--ask" => a.ask = true,
            "--json" => a.json = true,
            "--defaults" => a.defaults = true,
            "--provider" => {
                a.provider = Some(provider_value(value(&mut it, flag)?, T3_ONLY)?);
            }
            "--custom-url" => a.custom_url = Some(value(&mut it, flag)?),
            "--custom-kind" => {
                let k = value(&mut it, flag)?;
                if !["openai", "anthropic"].contains(&k.as_str()) { bail!("--custom-kind is openai or anthropic") }
                a.custom_kind = Some(k);
            }
            "--custom-key-env" => a.custom_key_env = Some(value(&mut it, flag)?),
            "--decider-precision" => {
                let p = value(&mut it, flag)?;
                a.precision = Some(match p.as_str() { "4" | "4bit" => "4bit", "8" | "8bit" => "8bit", "16" | "16bit" => "16bit", _ => bail!("--decider-precision is 4, 8 or 16") }.into());
            }
            "--voice" => a.voice = Some(value(&mut it, flag)?),
            "--user-name" => a.user_name = Some(value(&mut it, flag)?),
            "--name" => a.name = Some(value(&mut it, flag)?),
            "--mark" => {
                let m = value(&mut it, flag)?;
                if !MARKS.contains(&m.as_str()) { bail!("--mark is one of {}", MARKS.join(", ")) }
                a.mark = Some(m);
            }
            "--home" => a.home = Some(PathBuf::from(value(&mut it, flag)?)),
            "--t3" => a.t3 = Some(match value(&mut it, flag)?.as_str() { "connect" => true, "skip" => false, _ => bail!("--t3 is connect or skip") }),
            "--harnesses" => a.harnesses = Some(match value(&mut it, flag)?.as_str() { "set" => true, "leave" => false, _ => bail!("--harnesses is set or leave") }),
            "--vella" => a.vella = match value(&mut it, flag)?.as_str() { "add" => true, "skip" => false, _ => bail!("--vella is add or skip") },
            "--arsenal" => a.arsenal = match value(&mut it, flag)?.as_str() { "add" => true, "skip" => false, _ => bail!("--arsenal is add or skip") },
            "--open-permissions" => a.open_permissions = true,
            "--finish" => a.finish = true,
            "--timeout" => a.timeout = Some(value(&mut it, flag)?.parse().context("--timeout is seconds")?),
            other => bail!("unknown flag {other} (see --help)"),
        }
    }
    if a.provider.as_deref() == Some("custom") && a.custom_url.is_none() { bail!("--provider custom needs --custom-url") }
    Ok(a)
}

/// `--defaults`' provider: the coding agent it runs inside, when that is a subscription Heimdall can use.
pub fn default_provider(env: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    if env("CLAUDECODE").as_deref() == Some("1") { return Some("claude-code") }
    if env("CODEX_HOME").is_some() || env("CODEX_SANDBOX").is_some() { return Some("codex") }
    None
}

/// The one question, when the provider can't be decided.
pub const QUESTION: &str = "Which should run Heimdall's agent: your Claude Code, Codex or OpenCode Go subscription, this Mac (a 17.4 GB model), or a server of your own?";

/// The commands the flags ask for (the provider resolved), in the window's order.
pub fn commands(a: &Args, provider: Option<&str>) -> Vec<Command> {
    let mut c = vec![];
    if let Some(n) = &a.user_name { c.push(Command::UserName { name: n.clone() }) }
    // `t3` (public-t3) is no provider: it is the T3 connection below.
    if let Some(p) = provider.filter(|p| *p != "custom" && *p != "t3") { c.push(Command::Provider { provider: p.into() }) }
    let precision = a.precision.clone().or_else(|| a.defaults.then(|| "4bit".to_string()));
    if let Some(p) = precision { c.push(Command::DeciderPrecision { precision: p }) }
    // A mark brings its persona (name and voice); the name and voice given come after it and win.
    if let Some(m) = &a.mark { c.push(Command::Mark { mark: m.clone() }) }
    if let Some(v) = &a.voice { c.push(Command::Voice { name: v.clone() }) }
    if let Some(n) = &a.name { c.push(Command::Name { name: n.clone() }) }
    if a.open_permissions { c.push(Command::OpenPermissions) }
    let t3 = a.t3.or_else(|| matches!(provider, Some("claude-code" | "t3")).then_some(true));
    if let Some(connect) = t3 { c.push(Command::T3 { connect }) }
    if let Some(set) = a.harnesses { c.push(Command::Harnesses { set }) }
    if a.vella { c.push(Command::Vella) }
    if a.arsenal { c.push(Command::Arsenal) }
    // Last: moving the home relaunches Heimdall, and nothing queued after it would survive.
    if let Some(h) = &a.home { c.push(Command::Home { path: h.clone() }) }
    c
}

/// `--plan`: what would happen, as lines (step, detail).
pub fn plan(a: &Args, provider: Option<&str>) -> Vec<(String, String)> {
    let lock = crate::model_store::Lock::embedded();
    let precision = a.precision.clone().unwrap_or_else(|| "4bit".into());
    let p = decide::precision::Precision::from_key(&precision).unwrap_or_default();
    let mut lines = vec![];
    let mut total = 0;
    for id in crate::model_store::first_run_groups(p) {
        if let Some(g) = lock.group(&id) {
            total += g.bytes();
            lines.push((format!("download:{id}"), format!("{} {} from Hugging Face", g.title, crate::pipeline::setup_ready::gb(g.bytes()))));
        }
    }
    match provider {
        // ---- public-t3 ----
        Some("t3") => lines.push(("agent".into(), "T3 Code (installed if missing, connected); needs an agent account signed in there (Claude Code, Codex, Grok or Antigravity)".into())),
        Some("claude-code") => lines.push(("agent".into(), "Claude Code through T3 Code (installed if missing, connected); needs Claude Code signed in".into())),
        Some("codex") => lines.push(("agent".into(), "Codex: the user approves the ChatGPT sign-in in the browser".into())),
        Some("opencode-go") => lines.push(("agent".into(), "OpenCode Go: the user approves the device sign-in in the browser".into())),
        Some("local") => {
            lines.push(("agent".into(), "This Mac: Qwen3.8 27B on the built-in engine, needs about 20 GB of free memory".into()));
            lines.push(("download:engine".into(), "Qwen3.8 27B 17.4 GB from Hugging Face".into()));
            total += 17_378_626_464;
        }
        Some("custom") => lines.push(("agent".into(), format!("Custom server {}", a.custom_url.clone().unwrap_or_default()))),
        _ => lines.push(("agent".into(), format!("needs the user: {QUESTION}"))),
    }
    lines.push(("download:total".into(), crate::pipeline::setup_ready::gb(total)));
    if a.open_permissions {
        lines.push(("permissions".into(), "the user clicks Allow for the Microphone (required), and may turn on Screen Recording and Accessibility in System Settings (optional)".into()));
    }
    lines
}

fn out(json: bool, step: &str, state: &str, detail: &str) {
    if json {
        println!("{}", serde_json::json!({"step": step, "state": state, "detail": detail}));
    } else {
        println!("{step}: {detail}");
    }
}

fn print_status(json: bool, s: &Status) {
    for r in &s.rows {
        let detail = [r.detail.clone(), r.why.clone(), r.fix.clone().map(|f| format!("fix: {f}"))].into_iter().flatten().collect::<Vec<_>>().join(" \u{b7} ");
        out(json, &format!("ready:{}", r.key), &r.state, &detail);
    }
}

pub const HELP: &str = "Heimdall setup: set Heimdall up from a coding agent (docs/setup.md is the full reference).

  setup --plan [flags] [--json]       what would happen; changes nothing
  setup --defaults [flags] [--json]   the window's suggestions, with any flag given taking precedence
  setup [flags] [--json]              only the flags given
  setup --check [--json]              Getting ready's checklist now (exit 0 all green, 2 needs the user, 4 agent failed)
  setup --wait [--timeout S] [--json] --check until green, the user is needed, or the timeout (default 1800 s)
  setup --wizard                      open the Setup window
  setup --verify [--ask] [--json]     the numbered self-check after an install (docs/install-by-agent.md, Verify);
                                      --ask sends one test turn and waits for its spoken answer (exit 0 all pass)
  setup --list-microphones [--json]   the inputs the settings' `microphone` can name (uid, name, default)

Flags: --provider claude-code|codex|opencode-go|local|custom  --custom-url URL  --custom-kind openai|anthropic
  --custom-key-env VAR (the variable's NAME; never a key)  --decider-precision 4|8|16  --voice NAME  --user-name TEXT
  --name TEXT  --mark helmet|sparkle|leaf|moon.stars|bird|cat|hare|flame|bolt|crown|eye|atom  --home PATH
  --t3 connect|skip  --harnesses set|leave  --vella add|skip  --arsenal add|skip  --open-permissions  --finish

For an agent: ask the user one question only if --defaults can't pick the provider (exit 2 says so). Run --plan and
show the user; run with --open-permissions and tell the user, one sentence each, the clicks only they can make
(Microphone, required: Allow in the prompt; Screen Recording and Accessibility, optional: System Settings > Privacy &
Security; a browser sign-in). Then --wait; when only the \"phrase\" row is left, tell the user to say it (Setup's last
step is theirs: \"Heimdall, show me what you can do\", with Heimdall's name) and run --finish, which waits for it. A red Microphone row (\"No microphone
found\", \"No sound from ...\") needs the user to plug one in or pick one in Setup. Heimdall must be running.";

/// `Heimdall setup …`: prints its lines and returns the exit code.
pub fn run(args: &[String], data: &Path, env: impl Fn(&str) -> Option<String>) -> i32 {
    let a = match parse(args) {
        Ok(a) => a,
        Err(e) => { eprintln!("{e:#}"); return 1; }
    };
    if a.mode == Mode::Help { println!("{}", help(T3_ONLY)); return 0; }
    if a.mode == Mode::Microphones { return list_microphones(a.json); }
    // ---- public-t3 ---- nothing to choose there: --defaults and --plan say T3 Code.
    let default = || if T3_ONLY { Some("t3") } else { default_provider(&env) };
    let provider = a.provider.as_deref().or_else(|| if a.defaults || (T3_ONLY && a.mode == Mode::Plan) { default() } else { None });
    if a.mode == Mode::Plan {
        for (step, detail) in plan(&a, provider) { out(a.json, &step, if step == "agent" && provider.is_none() { "needs_user" } else { "planned" }, &detail); }
        return if provider.is_none() && (a.defaults || a.provider.is_some()) { 2 } else { 0 };
    }
    let now = agent::now_ms();
    let status = Status::load(data).filter(|s| s.fresh(now));
    if status.is_none() {
        out(a.json, "heimdall", "failed", "Heimdall isn't running: open Heimdall Alpha, then run this again");
        return 1;
    }
    match a.mode {
        Mode::Check => {
            let s = status.unwrap_or_default();
            print_status(a.json, &s);
            // Still on its way is "anything else" (1) for --check; --wait waits it out.
            return match s.exit_code() { 3 => 1, code => code };
        }
        Mode::Wait => {
            let until = std::time::Instant::now() + Duration::from_secs(a.timeout.unwrap_or(1800));
            loop {
                let s = Status::load(data).unwrap_or_default();
                if !s.fresh(agent::now_ms()) {
                    out(a.json, "heimdall", "failed", "Heimdall stopped running");
                    return 1;
                }
                let code = s.exit_code();
                if code == 0 || code == 2 || code == 4 || std::time::Instant::now() >= until {
                    print_status(a.json, &s);
                    return if code == 3 { 1 } else { code };
                }
                std::thread::sleep(Duration::from_secs(5));
            }
        }
        Mode::Verify => return run_verify(&a, data),
        Mode::Wizard => {
            return match write_request(data, &[Command::Wizard]) {
                Ok(_) => { out(a.json, "wizard", "done", "Setup opens in Heimdall"); 0 }
                Err(e) => { out(a.json, "wizard", "failed", &format!("{e:#}")); 1 }
            };
        }
        _ => {}
    }
    let mut commands = commands(&a, provider);
    if provider == Some("custom") {
        let kind = if a.custom_kind.as_deref() == Some("anthropic") { "anthropic-compatible" } else { "openai-compatible" };
        let key = match &a.custom_key_env {
            Some(var) => match env(var) { Some(k) => k, None => { out(a.json, "agent", "failed", &format!("${var} is not set")); return 4; } },
            None => String::new(),
        };
        match connect_custom(kind, a.custom_url.as_deref().unwrap_or_default(), &key, &crate::custom_opencode::Env { data: data.to_path_buf(), ..crate::custom_opencode::Env::current() }, &crate::custom_opencode::Real) {
            Ok(done) => {
                let instance = done.as_ref().map(|d| d.instance.clone());
                let model = done.as_ref().and_then(|d| crate::custom_opencode::test_pick(&d.models).map(crate::custom_opencode::Connected::slug));
                let said = instance.as_ref().map_or(String::new(), |i| format!("; T3 Code\u{2019}s `{i}` instance runs it and is on the allowed accounts"));
                let adopted = model.as_ref().map_or(String::new(), |m| format!("; {m} runs the agent and Background Tasks where none is chosen"));
                out(a.json, "agent", "done", &format!("the custom server answered and is kept{said}{adopted}"));
                commands.insert(0, Command::CustomConnected { provider: kind.into(), instance, model })
            }
            Err(why) => { out(a.json, "agent", "failed", &why); return 4; }
        }
    }
    // Setup ends when the user says its phrase (Toby, 5 Nov 09:44); no agent can say it for them. --finish waits for it.
    if a.finish {
        if status.as_ref().is_some_and(|s| s.done) { out(a.json, "finish", "done", "Setup is finished"); return 0; }
        let ready = status.as_ref().is_some_and(Status::ready_for_phrase);
        if !ready {
            out(a.json, "finish", "needs_user", "not every Getting ready row is green yet: run --check");
            if let Some(s) = &status { print_status(a.json, s) }
            return 2;
        }
        let name = ui::identity::current().name;
        out(a.json, "finish", "needs_user", &format!("waiting for the user to say \u{201c}{name}, show me what you can do\u{201d}: tell them, in one sentence"));
        let until = std::time::Instant::now() + Duration::from_secs(a.timeout.unwrap_or(1800));
        loop {
            let s = Status::load(data).unwrap_or_default();
            if !s.fresh(agent::now_ms()) { out(a.json, "heimdall", "failed", "Heimdall stopped running"); return 1; }
            if s.done { out(a.json, "finish", "done", "the user said it: Setup is finished and the agent answers"); return 0; }
            if std::time::Instant::now() >= until { print_status(a.json, &s); return 2; }
            std::thread::sleep(Duration::from_secs(2));
        }
    }
    if commands.is_empty() && provider.is_none() && a.defaults {
        out(a.json, "agent", "needs_user", QUESTION);
        return 2;
    }
    match write_request(data, &commands) {
        Ok(_) => {
            for c in &commands { out(a.json, &step_name(c), "done", "handed to Heimdall") }
            // VM run D, 5 Dec: `--t3 connect` returned at the hand-over, so the agent's next step (its own server) ran
            // before T3 Code was installed. It now returns once Heimdall says T3 Code is connected (or the user must act).
            if commands.iter().any(|c| matches!(c, Command::T3 { connect: true })) {
                let home = heimdall_home::Env::current().user_home;
                let start = || { crate::custom_opencode::start_t3_once(&home, Duration::ZERO); };
                if let Some(code) = wait_for_t3(&a, data, &home, &start) { return code; }
            }
            if provider.is_none() && a.defaults { out(a.json, "agent", "needs_user", QUESTION); return 2; }
            if matches!(provider, Some("codex" | "opencode-go")) { out(a.json, "agent", "needs_user", "approve the sign-in in the browser page Heimdall opened"); return 2; }
            if a.open_permissions { out(a.json, "permissions", "needs_user", "click Allow for the Microphone (required); Screen Recording and Accessibility in System Settings are optional"); return 2; }
            0
        }
        Err(e) => { out(a.json, "request", "failed", &format!("{e:#}")); 1 }
    }
}

/// After a `--t3 connect` hand-over: None once Heimdall's status says T3 Code is connected and T3 Code has run on this
/// Mac (`~/.t3/userdata`, which the own server's connect needs); Some(exit code) when the install failed or Heimdall
/// stopped (1), or the timeout passed first (2, the user must act). Connected but never run: `start_t3` opens T3 Code
/// once, in the background (review 1205: "connected" came back within one heartbeat on a Mac whose T3 Code had never
/// run, and the guide's next step stopped with "T3 Code has not run on this Mac yet").
fn wait_for_t3(a: &Args, data: &Path, user_home: &Path, start_t3: &dyn Fn()) -> Option<i32> {
    let asked = agent::now_ms();
    let until = std::time::Instant::now() + Duration::from_secs(a.timeout.unwrap_or(900));
    let (mut seen_fresh, mut started) = (false, false);
    loop {
        let s = Status::load(data).unwrap_or_default();
        let fresh = s.fresh(agent::now_ms());
        if fresh && s.facts.t3_connected {
            if user_home.join(".t3/userdata").is_dir() { out(a.json, "t3", "done", "T3 Code is installed, connected and has started"); return None; }
            if !started { started = true; start_t3(); }
        }
        if let Some((_, why)) = s.facts.t3_install_failed.as_ref().filter(|(at, _)| fresh && *at >= asked) {
            out(a.json, "t3", "failed", &format!("T3 Code could not be installed: {why}"));
            return Some(1);
        }
        seen_fresh |= fresh;
        if seen_fresh && !fresh { out(a.json, "heimdall", "failed", "Heimdall stopped running"); return Some(1); }
        if std::time::Instant::now() >= until {
            let words = if !seen_fresh { "Heimdall is not running: open it, then run this again".to_string() }
                else if s.facts.t3_connected { "T3 Code has not started: open -a \"T3 Code\" once, then run this again".to_string() }
                else { "T3 Code isn't installed and connected yet: open -a \"T3 Code\", then run this again".to_string() };
            out(a.json, "t3", if seen_fresh { "needs_user" } else { "failed" }, &words);
            return Some(if seen_fresh { 2 } else { 1 });
        }
        std::thread::sleep(if cfg!(test) { Duration::from_millis(50) } else { Duration::from_secs(2) });
    }
}

fn step_name(c: &Command) -> String {
    serde_json::to_value(c).ok().and_then(|v| v["do"].as_str().map(str::to_owned)).unwrap_or_default()
}

#[cfg(test)]
#[path = "setup_cli_tests.rs"]
mod tests;
