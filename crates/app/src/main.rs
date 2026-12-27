// Night 1111 [input]: the composer's secret field.
mod secrets;
mod secret_ask; // night1206 secret: ask_secret, Heimdall's own secret card (bug note 2026-12-06T23-47-01)
// Which secret store a run gets, and the island pill when the Keychain stops answering (crates/keychain).
mod keychain_notice;
mod launch_permissions; // the grants Setup got, checked at every launch: asked again or a pill (an update can drop them)
mod api_providers;
mod drama3_verify;
mod edition;
mod archive;
mod embeddings;
mod gpu_lock; // the night pass's shared GPU lock: background heavy work waits while another job holds it
mod arsenal_yield; // arsenal-yield: Heimdall lets Arsenal have Jarvis's and the indexer's memory (docs/personal/arsenal-yield.md)
mod bridge;
mod bugs;
mod context_policy;
mod health;
mod diagnostics;
mod engine_picker;
mod inference_engine;
mod index;
mod mcp_timeline;
mod image_text; // incoming images' OCR at arrival and their search hits (bug note 2026-11-26T02-52-21)
mod background_probe;
// The lab comparison harness reads lab/timeline-diet/ (not in the public source): `--features lab-timeline`.
#[cfg(all(test, feature = "lab-timeline"))]
mod mcp_timeline_live;
mod mcp_frames;
mod mcp_clip;
mod mcp_actions;
mod fast_read;
mod latency;
mod night_runtime;
mod speech_split;
mod night_qa;
mod metrics;
mod pipeline;
mod settings;
mod word_fixes;
mod identity; // Personalise: the name (the wake word too), the user's name and the mark
mod settings_tool; // The agent's settings tool: every menu setting, through the menu's own actions
mod speakers_runtime;
mod voice_bank;
// Speaking ▸ the voice: Local (Drama 3, Phonon S) or API (ElevenLabs) (night 1022 menu).
mod speech_voice;
mod own_voice;
mod watchdog;
mod hang;
mod preflight;
mod drawing;
mod drops;
mod drop_reserve;
mod vella; // Vella's dictation state: dictated words never wake the agent (docs/vella.md)
mod lab_run;
mod island_agent;
mod islands;
mod chat_history;
mod chat_read;
mod worker_names; // names1215: a worker row's name is the Mac notch's public name for its thread
mod listener_guard; // ---- t3native ---- Heimdall T3 opens no microphone while another Heimdall listens
mod record; // ---- t3native ---- Heimdall T3: the conversation record its readers use instead of Pi's session
mod alpha2_relay; // public-t3: the first launch over an alpha.2 profile (the old agent's conversation into the journal)
mod pi_session; // the Pi session as Pi builds context: the plan refresher and the Goals shadow read it
mod goals; // Background Tasks ▸ Goals: the shadow that keeps Goals true (docs/goals.md)
// ---- t3native: journal ---- (relay-only: Heimdall T3 and the public edition from 0.2)
#[cfg(feature = "relay-only")]
mod journal_t3n; // the relay-only agent's journal: hooks installed, relay and crew threads captured (crates/journal)
#[cfg(any(not(feature = "public"), feature = "relay-only"))]
mod claude_cli; // the `claude` CLI and an account's environment: personas and the relay-only account sign-in
#[cfg(feature = "relay-only")]
mod account_watch; // The Claude accounts' sign-in, login expiry and subscription ends (docs/claude-relay.md, Relay outage)
#[cfg(feature = "relay-only")]
mod harness_t3n; // Heimdall T3's harness engine on each pass for the relay and crew threads (t3::harness)
// ---- end t3native ----
mod voice_namer;
mod voice_suggest;
mod background_model; // Background Tasks ▸ Model and its toggles
mod background_fallback; // a background job moves to the next backend while its pick is spent or down
mod background_gate; // Agent off stops every background model request
mod background_call; // the one Messages API path of every background job: prompt cache, $0.50 a run, spend
mod day_timeline; // Background Tasks ▸ Day Timeline: the left island of where the day went
mod setup_wizard; // Setup's actions: first launch, home folder, providers, T3 Code consent and install
mod emergency_recovery; // The recovery cards: what can take over when the agent's account fails, and the offer to go back
mod emergency_local; // Nothing can cover: the island offers the local engine (docs/claude-relay.md)
mod dns_clear; // fix1203 review: the one-tap clear of a Mac DNS cache stuck on a failure
mod relay_catalog; // Agent ▸ Model ▸ Claude Code subscription's models and accounts, from T3's live catalog
mod custom_opencode; // ---- pub1204 custom ---- the Custom provider in Heimdall T3: an OpenAI-compatible URL through OpenCode in T3 Code
mod emergency; // Emergency mode: the agent failed, a T3 thread covers (docs/emergency.md)
mod local_fallback; // ---- night1206 fallback ---- a local relay asks once before a cloud model stands in
mod harness_autonomy; // every agent harness back in its no-prompt mode at each start (docs/harness-autonomy.md)
#[cfg(not(feature = "public"))] // review 1203 #2: personal only (the owner's archive tool)
mod transcript_prune; // ---- night1201 system ---- the daily prune of archived transcripts, off until Toby's click
mod power_parts; // W, CPU, GPU and disk writes per part of Heimdall every 10 min (bug notes 2026-12-05T15-54-06, 2026-12-07T22-26-50 #5)
mod resource_watch; // swap growth and surges warn the agent; GPU time per part of Heimdall in a `gpu:` line
mod swap_guard; // a swap surge pauses the crew's runaway process (bug note 2026-12-02T03-17-44)
mod home_change; // the home folder: fixed at start, changed by the setup wizard (docs/home.md)
mod relocate; // Move to Applications: a public copy run from outside Applications offers to move itself (Foster item 9)
mod t3native_folder; // t3native: the one folder: paths rewritten after a move, voice weights found (docs/t3native/one-folder.md)
#[cfg(feature = "t3-coexist")]
mod t3native_gaze; // ---- t3native ---- the installed Heimdall's gaze calibration copied on Heimdall T3's first run
mod t3native_daily; // ---- t3native ---- Heimdall T3 takes the phone and the deny-list hook while no other Heimdall runs
mod t3native_secrets; // ---- t3native ---- the switchover's Keychain handover (`--import-installed-secrets`, `--secrets-status`)
mod updates; // in-app updates, public edition only (docs/updates.md)
mod model_store; // first-run model downloads into <data>/models, public edition (docs/models.md)
#[cfg(feature = "t3native")]
mod chat_sync; // History v1: the phone pages its chat history from a ledger, `POST /v1/chat/sync` (phone-five/mac.md, 14 Dec)
#[cfg(feature = "phone")]
mod remote; // the phone endpoint: one loopback listener for the HeimdallRemote bridge (docs/personal/remote.md)
#[cfg(feature = "phone")]
mod remote_jobs; // the phone's job islands and thread questions, tapped from the islands host (docs/personal/remote.md)
#[cfg(feature = "phone")]
mod remote_presence; // point 10: arriving home or leaving wakes the agent with one short notice
#[cfg(feature = "phone")]
mod remote_listen; // 13 Nov: a press, an audio turn or the live mic with Listening off turns it on and waits for its models
#[cfg(feature = "phone")]
mod remote_settings; // the phone's copy of the menu's switches, both ways (docs/personal/remote.md, "Settings")
#[cfg(not(feature = "phone"))]
mod phone_off;
#[cfg(not(feature = "phone"))]
use phone_off::{phone_listen, phone_mic, remote, remote_jobs, remote_listen, remote_presence, remote_settings};
mod capabilities; // panels/1: what each device can do now, and why not (Assistant/Plans/heimdall-panels-2026-12-13.md)
mod panels; // panels/1: interactive panels on the Mac and the phone, composed by the agent (docs/personal/panels.md)
#[cfg(feature = "phone")]
mod phone_mic; // the phone's live microphone: one more microphone in the listening pipeline (docs/personal/remote.md)
#[cfg(feature = "phone")]
mod presence; // night1114: where Toby is (home, away since, unknown) on every delivery, and one notice per change
#[cfg(feature = "phone")]
mod phone_listen; // night1113: Heimdall opens a listening window on the phone after an unprompted reply; "not now" closes it
#[cfg(feature = "phone")]
mod bridge_supervisor; // the phone bridge as Heimdall's child, restarted when it exits (docs/personal/remote.md)
mod mcp_lab; // `--mcp-lab`: Heimdall's MCP server on a lab profile for an outside agent's test (MCP rebuild, 20 Nov)
#[cfg(feature = "phone")]
mod remote_lab_voice;
#[cfg(feature = "phone")]
mod remote_lab; // `--remote-lab`: that endpoint on a lab profile with a scripted agent (docs/personal/remote.md)
// Seeing's camera and gaze sense (personal edition, night 1120; docs/personal/gaze.md).
#[cfg(all(feature = "camera", not(feature = "public")))]
mod camera;
// ---- hands (n1122/gestures) ---- Heimdall T3's hand bar on the same camera (docs/personal/hands.md).
#[cfg(all(feature = "t3native", feature = "camera", not(feature = "public")))]
mod hand_bar; // (Heimdall T3 only)
#[cfg(feature = "t3native")]
mod hand_ask; // (Heimdall T3 only)
// ---- end hands ----
#[cfg(all(feature = "camera", not(feature = "public")))]
mod gaze_tools; // the attention mark on screenshots and the agent's `gaze` tool
#[cfg(not(feature = "public"))]
#[cfg(feature = "phone")]
mod remote_reports; // `phone_show`: a Mac report or image on the phone, over the bridge (docs/personal/remote.md, `report`)
#[cfg(not(feature = "public"))]
#[cfg(feature = "phone")]
mod remote_reports_md; // lane T (night 1111): `phone_show` renders a Markdown file to a page
#[cfg(not(feature = "public"))]
mod loki; // Loki, Heimdall's private mode (23 Nov): a separate conversation with its own thread and store (docs/personal/loki.md)
/// The public edition has no persona mode: what shared code asks of it (night1126, the public check).
#[cfg(feature = "public")]
mod persona { pub fn live() -> bool { false } }
#[cfg(not(feature = "public"))]
mod persona; // persona agents (23 Nov): Toby talks with a persona's own session, Heimdall steps aside (docs/personal/personas.md)
mod forget; // Forgetting a window of the archive: the agent's forget_range, `--forget-range`, the app's requests (docs/archive.md)
mod setup_cli; // `Heimdall setup`: a coding agent sets Heimdall up through the window's actions (docs/setup.md)
#[cfg(test)]
mod serde_order_tests {
    /// The app's JSON objects keep sorted keys: the decider's questions and tool results are byte-for-byte goldens.
    /// Fails when serde_json's preserve_order reaches this build (Splash turns it on): build and test Splash on its own.
    #[test]
    fn json_objects_keep_sorted_keys_in_the_apps_build() {
        let v = serde_json::json!({"b": 1, "a": 2});
        assert_eq!(v.to_string(), r#"{"a":2,"b":1}"#, "serde_json preserve_order leaked into the app's build");
    }
}
use anyhow::{bail, ensure, Context, Result};
use crossbeam_channel::{bounded, select, unbounded};
use settings::Settings;
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};


mod live_loop;
mod vella_asr; // Vella borrows the loaded Parakeet Ultra over a Unix socket (docs/vella.md, Channel 2)
mod replay_modes;
use self::{live_loop::*, replay_modes::*};

#[derive(Default)]
struct Args {
    replay: Option<PathBuf>,
    ui: bool,
    models: Option<PathBuf>,
    data: Option<PathBuf>,
    idle: Option<u64>,
    source: String,
    settings_only: bool,
    set_dry: Option<bool>,
    floor: Option<u64>,
    realtime: bool,
    streams: usize,
    macmon: Option<PathBuf>,
    night_replay_smoke: bool,
    night_lab_worker: bool,
    lab_scenario: Option<PathBuf>,
    remote_lab: bool,
    #[cfg(feature = "phone")]
    remote_port: Option<u16>,
    mcp_lab: bool,
    lab_minutes: Option<u64>,
}
fn args() -> Result<Args> {
    let mut a = Args {
        source: "mic".into(),
        streams: 1,
        ..Default::default()
    };
    let mut it = std::env::args().skip(1);
    while let Some(v) = it.next() {
        match v.as_str() {
            "--night-replay-smoke" => a.night_replay_smoke = true,
            "--night-lab-worker" => a.night_lab_worker = true,
            "--replay" => {
                a.replay = Some(it.next().context("--replay needs WAV or directory")?.into())
            }
            "--lab-scenario" => {
                a.lab_scenario = Some(it.next().context("--lab-scenario needs a scenario file")?.into())
            }
            #[cfg(feature = "phone")]
            "--remote-lab" => a.remote_lab = true,
            "--mcp-lab" => a.mcp_lab = true,
            "--minutes" => a.lab_minutes = Some(it.next().context("--minutes needs a number")?.parse()?),
            #[cfg(feature = "phone")]
            "--remote-port" => a.remote_port = Some(it.next().context("--remote-port needs a port")?.parse()?),
            "--ui" => a.ui = true,
            "--models" => a.models = Some(it.next().context("--models needs directory")?.into()),
            "--data-dir" => a.data = Some(it.next().context("--data-dir needs directory")?.into()),
            "--idle-seconds" => {
                a.idle = Some(it.next().context("--idle-seconds needs value")?.parse()?)
            }
            "--realtime" => a.realtime = true,
            "--streams" => {
                a.streams = it.next().context("streams missing")?.parse()?;
                ensure!((1..=8).contains(&a.streams), "streams must be 1..8");
            }
            "--macmon" => a.macmon = Some(it.next().context("macmon path missing")?.into()),
            "--source" => {
                a.source = it.next().context("--source needs mic, discord or app")?;
                ensure!(
                    matches!(a.source.as_str(), "mic" | "discord" | "app" | "mixed"),
                    "invalid fake source"
                );
            }
            "--set-dry-run" => {
                a.set_dry = Some(it.next().context("dry-run needs true/false")?.parse()?);
                a.settings_only = true;
            }
            "--free-space-floor-gib" => {
                a.floor = Some(
                    it.next()
                        .context("floor missing")?
                        .parse::<u64>()?
                        .checked_mul(1073741824)
                        .context("floor overflow")?,
                );
                a.settings_only = true;
            }
            "--help" => {
                println!("Heimdall: menu-bar app (dry-run by default).\n  --replay WAV_OR_DIR [--source mic|discord|app|mixed] [--ui] [--realtime] [--streams 1..8] [--macmon PATH] [--data-dir DIR]\n  --idle-seconds 10..60 [--data-dir DIR] (no capture or permissions)\n  --models DIR\n  --mcp-lab --data-dir DIR [--minutes N] (the MCP server on a lab profile for an outside agent; docs/agent-guide.md)\n  --set-dry-run true|false | --free-space-floor-gib N (minimum 1)\nReplay always forces dry-run and an isolated data directory.");
                std::process::exit(0);
            }
            _ => bail!("unknown argument: {v}"),
        }
    }
    ensure!(
        !(a.replay.is_some() && a.idle.is_some()),
        "replay and idle are separate modes"
    );
    Ok(a)
}
fn models() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let bundled = exe
        .parent()
        .context("binary parent")?
        .join("../Resources/models");
    if bundled.is_dir() {
        Ok(bundled)
    } else {
        let local = PathBuf::from("models");
        ensure!(local.is_dir(), "Runtime models unavailable; use --models for an offline build");
        Ok(local)
    }
}
/// The live app forgets a `T3CODE_THREAD_ID` it was started with (an installer or relaunch run inside a T3 thread):
/// otherwise every long-lived helper it starts and launchd adopts (the `--heimdall-guardian` wrapper, the setsid
/// Splash engine, the detached `update --plan` installer, a `--heimdall-relaunch`) carries the id and holds that
/// thread open as its watcher (t3::watchers). Command-line and lab modes keep it: they run as the calling thread's own
/// work. Workers T3 starts get their id from T3, never from Heimdall, so they still count. Returns whether it ran.
fn drop_inherited_thread(live_app: bool, remove: &mut dyn FnMut(&str)) -> bool {
    if live_app {
        remove(heimdall_emergency::approvals::THREAD_ENV);
    }
    live_app
}
#[cfg(test)]
mod inherited_thread_tests {
    use super::drop_inherited_thread;
    use heimdall_emergency::approvals::THREAD_ENV;

    fn env_of(cmd: &mut std::process::Command) -> String {
        String::from_utf8(cmd.output().unwrap().stdout).unwrap()
    }

    /// Bug: the installed app relaunched by an installer thread kept `T3CODE_THREAD_ID`, so its adopted helpers held
    /// the installer's task open. A helper started after the drop carries no id; a worker given its id explicitly
    /// (T3's own way) still does; lab and command-line modes keep the caller's id.
    #[test]
    fn the_live_app_drops_an_inherited_thread_id_and_workers_keep_theirs() {
        let mut helper = std::process::Command::new("/usr/bin/env");
        helper.env(THREAD_ENV, "installer");
        assert!(drop_inherited_thread(true, &mut |k| { helper.env_remove(k); }));
        assert!(!env_of(&mut helper).contains(THREAD_ENV), "an adopted helper inherited the installer's thread");

        let mut worker = std::process::Command::new("/usr/bin/env");
        worker.env(THREAD_ENV, "installer");
        assert!(drop_inherited_thread(true, &mut |k| { worker.env_remove(k); }));
        worker.env(THREAD_ENV, "t-worker");
        assert!(env_of(&mut worker).contains(&format!("{THREAD_ENV}=t-worker")));

        let mut lab = std::process::Command::new("/usr/bin/env");
        lab.env(THREAD_ENV, "t-caller");
        assert!(!drop_inherited_thread(false, &mut |k| { lab.env_remove(k); }));
        assert!(env_of(&mut lab).contains(&format!("{THREAD_ENV}=t-caller")));
    }
}
fn main() -> Result<()> {
    if let Some(status) = agent::guardian_mode() { std::process::exit(status); }
    // This edition's pointer and profile, for this process and every child (docs/home.md); still single-threaded.
    std::env::set_var("HEIMDALL_BUNDLE_ID", edition::BUNDLE_ID);
    // A local, explicit export never starts the relay, microphone or model.
    if std::env::args().nth(1).as_deref() == Some("--flag-mini") {
        return voicebank::flag_mini_cli(std::env::args().skip(2));
    }
    diagnostics::raise_open_file_limit();
    // ---- t3native ---- the switchover's Keychain handover: before anything else touches the Keychain (its own store
    // turns prompts off for the process, and the handover's reads must be able to ask).
    if let Some(status) = t3native_secrets::mode() { std::process::exit(status); }
    // Pi's per-request key command for a Console sign-in: prints the current token and exits, nothing else.
    if let Some(status) = agent::console::token_mode() { std::process::exit(status); }
    if night_runtime::child_mode()? { return Ok(()); }
    // ---- t3native ---- `--listener-check`: which edition this is, its MCP server name and whether it would open the
    // microphone now (`listener_guard`: another Heimdall using a microphone). Reads Core Audio only; opens nothing.
    if edition::COEXIST && std::env::args().nth(1).as_deref() == Some("--listener-check") {   // F25: Heimdall T3 only
        println!("{}", listener_guard::report());
        return Ok(());
    }
    // ---- t3native ---- `--calibration-import`: the first run's gaze calibration import on this profile, one JSON line
    // (lab runs: `HEIMDALL_DATA` and `HEIMDALL_T3_CALIBRATION_FROM` name lab folders; the installed one is never read).
    #[cfg(feature = "t3-coexist")]
    if std::env::args().nth(1).as_deref() == Some("--calibration-import") {
        let data = std::env::var_os("HEIMDALL_DATA").map(std::path::PathBuf::from).context("--calibration-import needs HEIMDALL_DATA (a lab folder)")?;
        println!("{}", t3native_gaze::report(&data));
        return Ok(());
    }
    // Scheduled wakes from local agents outside the app (agent::wakes, selfwake night 21 Oct): writes one wake into the
    // data dir's schedule, prints one line and exits; the running app fires it within one heartbeat (docs/mcp.md).
    if std::env::args().nth(1).as_deref() == Some("--schedule-wake") {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        match agent::wakes::cli(&rest, settings::default_data) {
            Ok(line) => { println!("{line}"); return Ok(()); }
            Err(e) => { eprintln!("{e:#}"); std::process::exit(2); }
        }
    }
    // Crewmates' way in for local processes (t3::crew::cli, docs/crew.md): queues one message for an existing
    // crewmate in the data dir's crew store, prints one line and exits; the running app delivers it on its next pass.
    if std::env::args().nth(1).as_deref() == Some("--crew") {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        match t3::crew::cli(&rest, settings::default_data, &mut std::io::stdin()) {
            Ok(line) => { println!("{line}"); return Ok(()); }
            Err(e) => { eprintln!("{e:#}"); std::process::exit(2); }
        }
    }
    // The taste ledger from the command line (agent::taste): reviews of a date range, adding entries, search.
    if std::env::args().nth(1).as_deref() == Some("--taste") {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        match agent::taste::cli(&rest, settings::default_data, &mut std::io::stdin()) {
            Ok(text) => { println!("{text}"); return Ok(()); }
            Err(e) => { eprintln!("{e:#}"); std::process::exit(2); }
        }
    }
    // The private layer of the agent's prompt (agent::environment): show it as the agent gets it, check it (the
    // weekly audit), or rewrite its generated block now. Reads settings.json and the Mac; never the Keychain.
    if std::env::args().nth(1).as_deref() == Some("--environment") {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        match settings::default_data().and_then(|data| agent::environment::cli(&rest, &data)) {
            Ok(text) => { println!("{text}"); return Ok(()); }
            Err(e) => { eprintln!("{e:#}"); std::process::exit(2); }
        }
    }
    // night1130 persona-threads: `--persona-check` (one hidden `claude -p` turn of a persona) is gone with the hidden
    // sessions; a persona's turn is a turn of his visible T3 thread (persona/thread.rs).
    // ---- t3native ---- `--relay-choices`: each enabled T3 instance and whether its small check passed
    // (emergency_outage.rs). Changes nothing; the checks' threads are archived.
    #[cfg(feature = "relay-only")]
    if std::env::args().nth(1).as_deref() == Some("--relay-choices") {
        match settings::default_data().and_then(|d| emergency::outage::choices_cli(&d)) {
            Ok(text) => { println!("{text}"); return Ok(()); }
            Err(e) => { eprintln!("relay choices: {e:#}"); std::process::exit(2); }
        }
    }
    // One small real call on the background model (background_probe.rs).
    if std::env::args().nth(1).as_deref() == Some("--background-probe") {
        let raw = std::env::args().nth(2).as_deref() == Some("raw");
        match settings::default_data().and_then(|d| if raw { background_probe::raw(&d) } else { background_probe::run(&d) }) {
            Ok(line) => { println!("{line}"); return Ok(()); }
            Err(e) => { eprintln!("background probe: {e:#}"); std::process::exit(2); }
        }
    }
    // The islands journal (islands/journal.rs): every island state and click, exported as JSON lines; read-only.
    if std::env::args().nth(1).as_deref() == Some("--islands-journal") {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        match islands::journal::cli(&rest, settings::default_data) {
            Ok(line) => { eprintln!("{line}"); return Ok(()); }
            Err(e) => { eprintln!("{e:#}"); std::process::exit(2); }
        }
    }
    // Forgetting a window of the archive (forget.rs, docs/archive.md "Forget a range"): a lab store in this process, the
    // real profile only through the running app (`--via-app`). Prints counts and exits.
    if std::env::args().nth(1).as_deref() == Some("--forget-range") {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        match forget::cli(&rest) {
            Ok(text) => { println!("{text}"); return Ok(()); }
            Err(e) => { eprintln!("{e:#}"); std::process::exit(2); }
        }
    }
    // `Heimdall setup …` (docs/setup.md): a coding agent drives Setup through the running app; prints and exits.
    if std::env::args().nth(1).as_deref() == Some("setup") {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        let data = settings::default_data()?;
        std::process::exit(setup_cli::run(&rest, &data, |k| std::env::var(k).ok()));
    }
    if std::env::current_exe()?.file_stem().and_then(|s| s.to_str()) == Some("speech-split-replay") { return pipeline::speech_split::replay(); }
    let a = args()?;
    // The app on a profile: a home move asked for last run happens now, before anything opens the data folder, and
    // the folders go to every child. Offline modes keep their isolated folders and never move anything.
    let live_app = a.replay.is_none() && a.idle.is_none() && !a.settings_only && !a.night_replay_smoke
        && !a.night_lab_worker && a.lab_scenario.is_none() && !a.remote_lab && !a.mcp_lab;
    // Still single-threaded: no helper of the app (guardian, Splash engine, installer, relaunch) inherits a T3 thread id.
    drop_inherited_thread(live_app, &mut |k| std::env::remove_var(k));
    // Move to Applications (public edition; Foster item 9, 3 Dec): a copy run from Downloads or a build's dist folder
    // can never use the Keychain (crates/keychain, rule 1), so before anything else starts the app offers to move
    // itself there. Move copies it, opens the copy and exits here; Not now or a failed move keep this copy running.
    relocate::at_launch(edition::PUBLIC, live_app, a.data.is_some());
    // Secrets (crates/keychain, 14 Nov): an offline mode or an explicit --data-dir never reads the login Keychain.
    keychain_notice::isolate(live_app, a.data.as_deref());
    let home_moved = if live_app { home_change::start(a.data.as_deref()).map_err(anyhow::Error::msg)? } else { None };
    // The post-install check's lab instance (lab/postinstall/): the real UI driven by a scenario on an isolated
    // profile; nothing else starts.
    if let Some(file) = a.lab_scenario.clone() {
        ensure!(a.data.is_some(), "--lab-scenario needs an explicit isolated --data-dir");
        let data = isolated_data(a.data, "lab")?;
        return lab_run::run(&file, data);
    }
    // The phone endpoint's lab instance (remote_lab.rs): the real endpoint on an isolated profile, a scripted agent,
    // no UI, capture, hotkeys, Keychain or T3; never Toby's profile, and never the live app's port.
    #[cfg(feature = "phone")]
    if a.remote_lab {
        ensure!(a.data.is_some(), "--remote-lab needs an explicit isolated --data-dir");
        let data = isolated_data(a.data, "remote-lab")?;
        // No engine host here: starting it would restore and run a saved external engine of the profile. The phone
        // contract's engine items are covered by `remote_settings_tests` with a test host.
        let model_root = if std::env::var("HEIMDALL_QR_LAB").as_deref() == Ok("transport") {
            std::path::PathBuf::new()
        } else { a.models.clone().map(Ok).unwrap_or_else(models)? };
        return remote_lab::run(&data, &model_root, remote::port(Some(a.remote_port.unwrap_or(remote_lab::PORT))));
    }
    // MCP rebuild (20 Nov): the MCP server on an isolated profile for an outside agent's end-to-end test (mcp_lab.rs):
    // no window, audio, capture stream, hotkey, Keychain or T3.
    if a.mcp_lab {
        ensure!(a.data.is_some(), "--mcp-lab needs an explicit isolated --data-dir");
        let data = isolated_data(a.data, "mcp-lab")?;
        return mcp_lab::run(&data, a.lab_minutes.unwrap_or(60));
    }
    diagnostics::startup_record(&a)?;
    if live_app {
        home_change::log_start(home_moved);
        // The install tool waits for this launch's readiness (public edition from its bundle; a no-op otherwise).
        updates::report(heimdall_update::readiness::Phase::Starting, "");
    }
    let model_root = a.models.clone().map(Ok).unwrap_or_else(models)?;
    if a.night_replay_smoke || a.night_lab_worker {
        ensure!(a.data.is_some(), "night diagnostic requires an explicit isolated --data-dir");
        let data=isolated_data(a.data,"night")?;
        let wav=a.replay.context("night diagnostic needs --replay WAV")?;
        return if a.night_lab_worker {night_qa::worker(&data,&model_root,&wav)} else {night_qa::replay(data,model_root,&wav)};
    }
    if a.settings_only {
        ensure!(
            a.replay.is_none() && a.idle.is_none(),
            "settings changes cannot be combined with replay/idle"
        );
        let data = a.data.unwrap_or(settings::default_data()?);
        let path = data.join("settings.json");
        let mut s = Settings::load(&path)?;
        if let Some(b) = a.set_dry {
            s.dry_run = b;
        }
        if let Some(n) = a.floor {
            ensure!(n >= 1073741824, "floor must be at least 1 GiB");
            s.free_space_floor_bytes = n;
        }
        s.save(&path)?;
        println!("Settings saved; the running app applies valid edits live. dry_run={} floor_bytes={}",s.dry_run,s.free_space_floor_bytes);
        return Ok(());
    }
    if let Some(secs) = a.idle {
        return idle(secs, a.data, model_root);
    }
    if let Some(p) = a.replay {
        let data = isolated_data(a.data, "replay")?;
        // No engine host in a replay: every capability stays `legacy`, and no saved external engine runs.
        if a.ui {
            let u = ui::Ui::handle();
            std::thread::spawn(move || {
                match replay(
                    &p,
                    &data,
                    &model_root,
                    &a.source,
                    Some(u),
                    a.realtime,
                    a.streams,
                    a.macmon.as_deref(),
                ) {
                    Ok(()) => {}
                    Err(e) => eprintln!("replay failed: {e:#}"),
                }
                u.send(ui::UiUpdate::Terminate);
            });
            ui::run(
                ui::Options {
                    fake_permissions: true,
                    ..Default::default()
                },
                |_| {},
            );
        }
        return replay(
            &p,
            &data,
            &model_root,
            &a.source,
            None,
            a.realtime,
            a.streams,
            a.macmon.as_deref(),
        );
    }
    let data = a.data.unwrap_or(settings::default_data()?);
    // ---- t3native ---- after a switchover Heimdall T3 keeps the installed Heimdall's names toward the outside (its MCP
    // server `heimdall`, its relay thread and titles, T3 consent): before anything names them (`takeover`).
    if crate::edition::COEXIST && heimdall_emergency::takeover::adopt(&data) { eprintln!("switchover: Heimdall T3 stands in for the installed Heimdall (MCP server heimdall, its relay thread)"); }
    let settings = Settings::load_and_migrate(&data.join("settings.json"))?;
    // Engine packages v1: the shared host starts below, off the launch path, once the pipeline's hook is attached.
    // ---- rename (pub1204/rename) ---- the first start of the renamed app (Heimdall.app, data folder renamed now): its
    // Launch at Login item, when on, is registered again for this bundle path (`pipeline::refresh_login`).
    if edition::T3_IDENTITY && home_change::renamed_now() && settings.launch_at_login {
        match pipeline::refresh_login() {
            Ok(()) => eprintln!("data folder rename: Launch at Login registered again for this bundle"),
            Err(e) => eprintln!("data folder rename: Launch at Login could not be registered again: {e:#}"),
        }
    }
    // ---- public-t3 ---- the relay-only public edition over an alpha.2 profile: Pi's conversation into the journal, before
    // the journal's writer opens; alpha.2's files untouched (alpha2_relay.rs).
    if edition::PUBLIC && edition::RELAY_ONLY { alpha2_relay::at_launch(&data); }
    // The names before anything reads them: the decider, the agent's first prompt, the recognizer, the UI.
    identity::publish(&settings.identity);
    word_fixes::load(&data);
    // The agent runtime now ships inside the app; earlier builds' downloaded copies go once.
    match agent::runtime::retire_downloaded(&data) {
        Ok((removed, bytes)) if !removed.is_empty() => eprintln!("Removed the downloaded agent runtime ({} MB): {}", bytes / 1_000_000, removed.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")),
        Ok(_) => {}
        Err(e) => eprintln!("Could not remove the downloaded agent runtime: {e:#}"),
    }
    // ---- Review fix S3 (night 1111): secrets from the composer's lock older than 24 hours go at launch (secrets.rs).
    match secrets::sweep(&heimdall_home::data_dir(), std::time::SystemTime::now()) {
        0 => {}
        n => eprintln!("Deleted {n} secret file(s) older than 24 hours"),
    }
    // Night 1111 second review S4: Heimdall runs for days, so the 24-hour promise needs an hourly sweep too.
    std::thread::Builder::new()
        .name("secret-sweep".into())
        .spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
            let n = secrets::sweep(&heimdall_home::data_dir(), std::time::SystemTime::now());
            if n > 0 {
                eprintln!("Deleted {n} secret file(s) older than 24 hours");
            }
        })
        .ok();
    let u = ui::Ui::handle();
    engine_picker::attach_ui(u, data.clone());
    u.send(ui::UiUpdate::EnginePackages(engine_picker::live().ui_state(&data)));
    // The public edition loads its models from `<data>/models`: the bundled small ones linked from the app, the big
    // ones downloaded there on first run (model_store.rs, docs/models.md). `--models` keeps a given folder.
    let model_root = if edition::PUBLIC && a.models.is_none() {
        model_store::open(&model_root, &data, Some(u)).unwrap_or_else(|e| {
            // Listening stays off with the reason in the menu (pipeline/model_downloads.rs), never on without Parakeet.
            eprintln!("Models folder in {} unavailable: {e:#}", data.display());
            model_store::set_unavailable(format!("{e:#}"));
            model_root
        })
    } else {
        model_root
    };
    // ---- Night 1022 [notch]: a floating island that newly needs Toby nudges the notch (the host's watcher publishes
    // `IslandsEvent::Changed`; islands/nudge.rs diffs it).
    islands::nudge::listen(move |question| u.send(ui::UiUpdate::FloatingNudge { question }));
    // ---- end night 1022 [notch]
    // The conversation the pulled-down notch shows, read from the agent's session file and the
    // archive's transcript on its own thread.
    chat_history::start(&data, u);
    let (tx, rx) = unbounded();
    // Share the exact tools before starting the pipeline: Off cannot wait for it.
    let tools = Arc::new(bridge::Tools::new(&model_root, &data));
    tools.initialize_delivery(&settings);
    // A blocked or refused Keychain item: one island pill per feature until it answers (keychain_notice.rs).
    keychain_notice::report(u, tools.clone());
    // In-app updates (public edition only): an interrupted update repaired, the menu row, the launch check.
    updates::launch(u, &tools);
    // Floating islands (night 1022): the watcher, the agent's island tools and the bundled helper's supervisor.
    // Show Islands on Streams, known before the host writes the helper's streams.json and launches it.
    islands::streams::set(settings.islands_on_streams);
    // Control Apps (night1111 computer control): the computer tool's switches, known before the agent starts.
    heimdall_computer::gate::set_enabled(settings.computer_control);
    heimdall_computer::gate::set_clicks(settings.computer_clicks);
    // The work screen's helper keeps its state files (for putting windows back after a crash) and its run log here.
    heimdall_computer::workscreen::set_data_dir(data.join("workscreen"));
    heimdall_computer::workscreen::register_recorder_exclusion();
    islands::display::set(settings.islands_display_lock()); // Islands Display (night 1107)
    islands::live::start(&data, settings.floating_islands_off, settings.islands_hidden, &tools);
    // A first provider connection selects its default model through the same queue as Toby's clicks.
    tools.api.set_actions(tx.clone());
    // Swap growth tells the agent, a surge at once and paused when the crew started it; the GPU time of each part of
    // Heimdall, every 10 busy minutes.
    resource_watch::start(tools.clone(), data.clone());
    // Claude Code, T3, Codex, OpenCode and Grok in their no-prompt modes; whatever an update changed is set back.
    harness_autonomy::start(&data, settings.harness_autonomy, true);
    // ---- night1201 system ---- the daily transcript prune's watcher: runs only once the user's click turned it on.
    // Personal: it checks copies in one user's own archive (grants are in every edition since 4 Dec; this grant is
    // not), and the public edition compiles it out (it names the owner's archive tool).
    #[cfg(not(feature = "public"))]
    if heimdall_emergency::grants::ENABLED { transcript_prune::start(&data); }
    let pipeline_tools = tools.clone();
    // The top of the recovery ladder: a real freeze of the live loop or the UI thread relaunches Heimdall, and Quit
    // always ends (watchdog.rs).
    let beats = Arc::new(watchdog::Beats::default());
    watchdog::spawn(
        beats.clone(),
        move |b: Arc<watchdog::Beats>| u.on_main(move || b.ui_beat()),
        watchdog::Relauncher { ui: u, data: data.clone(), tools: tools.clone(), showing_problem: false },
    )?;
    // Stacks of a UI thread or live loop silent past 2 s, in logs/hangs/ (hang.rs): evidence, not recovery.
    if let Err(e) = hang::spawn(beats.clone(), move |f| u.on_main(f), data.join("logs")) {
        eprintln!("Hang sampler did not start: {e}");
    }
    let error_tools = tools.clone();
    let (live_beats, error_data, callback_data) = (beats.clone(), data.clone(), data.clone());
    std::thread::Builder::new()
        .name("heimdall-app".into())
        .spawn(move || {
            if let Err(e) = live(data, model_root, settings, u, rx, pipeline_tools, live_beats.clone()) {
                eprintln!("Heimdall stopped: {e:#}");
                if let Err(log) = watchdog::RecoveryLog::record_error(&error_data, &format!("{e:#}")) {
                    eprintln!("Could not save Heimdall error: {log:#}");
                }
                // Quit asked to end: a teardown error is logged, never answered with a relaunch.
                if live_beats.is_quitting() { return; }
                u.send(ui::UiUpdate::Listen(ui::ListenState::Failed(e.to_string())));
                stopped_on_error(&error_data, &error_tools, u, &format!("{e:#}"));
            }
        })?;
    // The Agent window shows attachment images from the archive by id (read off the main thread).
    let archive_root = callback_data.join("archive");
    ui::set_attachment_loader(move |id| {
        let db = heimdall_archive::store::open(&archive_root).ok()?;
        heimdall_archive::records::image_bytes(&db, &archive_root, id).ok().map(|(_, bytes)| bytes)
    });
    // Drawing mode's Send captures through Heimdall's own Screen Recording path; the system profile lives with the
    // rest of Heimdall's data (measured on a build's first launch).
    drawing::install_grabber(tools.clone());
    // The agent's `settings` tool changes a setting through the menu's own callback, as a click (settings_tool.rs).
    let menu: mcp_actions::MenuCallback = Arc::new(ui_action_callback(tools.clone(), tx.clone(), u));
    // ---- every event (bug note 2026-11-13T13-55-33): each action's line names its source ----
    let labelled = |source: &'static str, menu: mcp_actions::MenuCallback| -> mcp_actions::MenuCallback {
        Arc::new(move |action| { diagnostics::action_line(source, &action); menu(action) })
    };
    *tools.mcp_actions.menu.lock().unwrap() = Some(labelled("agent tool", menu.clone()));
    // Engine packages v1: a settled selection (Mac, phone, or a saved one restored at start) reaches the pipeline as
    // `EngineSettled`; then the host starts on its own thread (scan, hashing, a saved engine's handshake), the menu and
    // the phone reading `switching` until it is ready and Heimdall running its current settings meanwhile.
    let engines_menu = labelled("engines", menu.clone());
    engine_picker::attach_pipeline(Arc::new(move |cap: heimdall_engines::Capability| engines_menu(ui::UiAction::EngineSettled { capability: cap.key().to_owned() })));
    engine_picker::start_host(callback_data.clone());
    // The phone endpoint (remote.rs, personal edition): turns from the HeimdallRemote bridge, island events back.
    // ---- t3native ---- Heimdall T3 starts the phone once no other Heimdall runs (t3native_daily.rs): the bridge folder
    // and its pairing are shared, and only one Heimdall drives the phone. The other editions start it at once, as before.
    // Panels (panels/1): a panel's taps run through the menu's own actions and reach the agent as notices.
    panels::live::set_executor(Box::new(panels::live::LiveExec { tools: tools.clone(), menu: labelled("panel", menu.clone()) }));
    #[cfg(feature = "phone")]
    {
        let phone = labelled("phone", menu);
        let (phone_data, phone_tools) = (callback_data.clone(), tools.clone());
        let start_phone = move || {
            remote::start_live(&phone_data, phone_tools, phone);
            bridge_supervisor::start_live(&phone_data);
            presence::start_live(); // night1114: the bridge's presence on every delivery (changes: remote_presence.rs)
        };
        // ---- t3native ---- round 3 review (sol B8): the phone's bridge is let go while another Heimdall is back, and taken
        // again once it has quit (`t3native_daily::watch_phone`).
        if edition::COEXIST { t3native_daily::watch_phone(start_phone, bridge_supervisor::pause_live, bridge_supervisor::resume_live); } else { start_phone(); }
    }
    // ---- end every event ----
    // ---- night1203 review-fixes ---- the gaze marker shows in his streams only while every recording leaves it out
    // (review 1203 #4).
    #[cfg(target_os = "macos")]
    ui::set_gaze_capture_check(screen::gaze_window_excluded);
    let options = ui::Options { system_profile: Some(callback_data.join("system.json")), ..ui::Options::default() };
    ui::run(options, live_action_callback(tools, tx, u, beats, callback_data));
}
/// The live loop ended on an error: nothing captures or answers any more, though the menu still works. The same
/// rung as a freeze: relaunch within the bound, else a red pill that relaunches on click. A damaged archive store
/// is never relaunched into (the next launch opens the same file): the pill says so and shows the archive.
fn stopped_on_error(data: &Path, tools: &bridge::Tools, u: ui::Ui, error: &str) {
    tools.record_diagnostic("health", serde_json::json!({"component":"heimdall", "state":"failed", "reason":error}));
    if pipeline::archive_damaged(error) {
        u.send(ui::UiUpdate::Health(ui::HealthCue::Problem {
            key: "disk".into(),
            part: ui::Part::Archive,
            label: "Archive database is damaged".into(),
            action: "Click to show it in Finder".into(),
            control: ui::HealthControl::ShowArchive,
        }));
    } else if watchdog::RecoveryLog::load(data).is_ok_and(|log| log.allows(watchdog::unix_now())) {
        u.send(ui::UiUpdate::Health(ui::HealthCue::Restarting { key: "heimdall".into(), part: ui::Part::Heimdall, label: "Restarting Heimdall…".into() }));
        if watchdog::relaunch_now(data, "the live loop ended on an error", true, tools).is_ok() { return; }
        u.send(ui::UiUpdate::Health(ui::HealthCue::Problem {
            key: "heimdall".into(), part: ui::Part::Heimdall, label: "Heimdall stopped".into(),
            action: "Click to restart it".into(), control: ui::HealthControl::Relaunch,
        }));
    } else {
        u.send(ui::UiUpdate::Health(ui::HealthCue::Problem {
            key: "heimdall".into(),
            part: ui::Part::Heimdall,
            label: "Heimdall stopped".into(),
            action: "Click to restart it".into(),
            control: ui::HealthControl::Relaunch,
        }));
    }
}
/// The live app's callback: the red pill's restart and the Quit watchdog, then `ui_action_callback`.
fn live_action_callback(
    tools: Arc<bridge::Tools>,
    tx: crossbeam_channel::Sender<ui::UiAction>,
    u: ui::Ui,
    beats: Arc<watchdog::Beats>,
    data: PathBuf,
) -> impl Fn(ui::UiAction) {
    let recovery_tools = tools.clone();
    let inner = ui_action_callback(tools, tx, u);
    move |action| {
        diagnostics::action_line("menu", &action);
        // Toby clicked "restart" on the red pill: relaunch whatever the automatic bound says, through a normal
        // Quit (the archive and deliveries drain), which the watchdog bounds even if the live loop is stuck.
        let action = match action {
            ui::UiAction::Health { control: ui::HealthControl::Relaunch, .. } => {
                if let Err(e) = watchdog::start_relaunch(&data, "user clicked restart", false, &recovery_tools)
                {
                    eprintln!("Relaunch helper failed: {e:#}");
                    return;
                }
                ui::UiAction::Quit
            }
            // Shown here, not by the live loop: the damaged-archive pill also appears after the loop has ended.
            ui::UiAction::Health { control: ui::HealthControl::ShowArchive, .. } => {
                if let Err(e) = std::process::Command::new("/usr/bin/open").arg(data.join("archive")).spawn() {
                    eprintln!("Show archive failed: {e:#}");
                }
                return;
            }
            other => other,
        };
        if matches!(action, ui::UiAction::Quit) {
            beats.quitting();
            // A compaction step in flight holds the archive locks every teardown write waits for: it stops now.
            heimdall_archive::compact::preempt_all();
            #[cfg(feature = "phone")]
            bridge_supervisor::stop_live();
        }
        inner(action)
    }
}
const AGENT_OFF: &str = "Agent is off";

/// A window or island action the app could not take, in Toby's words (the error goes to the log).
fn refusal(e: &anyhow::Error) -> &'static str {
    if e.downcast_ref::<agent::delivery::DeliveryBlocked>().is_some() { AGENT_OFF } else { "The agent isn't running" }
}

/// Called synchronously by the native menu selectors, before settings are queued.
fn ui_action_callback(
    tools: Arc<bridge::Tools>,
    tx: crossbeam_channel::Sender<ui::UiAction>,
    u: ui::Ui,
) -> impl Fn(ui::UiAction) {
    move |action| {
        // Intent is synchronous; applying this or any older settings action
        // later cannot change it. Every On has a newer latch generation.
        use agent::delivery::StopReason;
        match action {
            // ---- night1206 secret ---- the secret card (secret_ask.rs): its value to a one-use file, Cancel or Esc
            // as "cancelled"; it never answers on the agent's question path, and the value is never logged.
            ui::UiAction::AskSecret { request_id, secret } => {
                secret_ask::answered(request_id, secret);
                return;
            },
            ui::UiAction::AgentNotice(ui::agent_notice::AgentNoticeAction::Dismiss { ref request_id }) if ui::agent_notice::is_secret_card(request_id) => {
                secret_ask::cancelled(request_id.clone());
                return;
            },
            ui::UiAction::AgentNotice(
                ui::agent_notice::AgentNoticeAction::Answer { ref request_id, .. } | ui::agent_notice::AgentNoticeAction::Pick { ref request_id, .. },
            ) if ui::agent_notice::is_secret_card(request_id) => return,
            // ---- end ----
            // The app's own cards (suggestions, relay recovery, local model, voice names) are answered by the live
            // loop (`pipeline::app_owns_card`), not the agent: on to `tx.send` below.
            ui::UiAction::AgentNotice(
                ui::agent_notice::AgentNoticeAction::Answer { ref request_id, .. }
                | ui::agent_notice::AgentNoticeAction::Pick { ref request_id, .. }
                | ui::agent_notice::AgentNoticeAction::Dismiss { ref request_id },
            ) if pipeline::app_owns_card(request_id) => {},
            ui::UiAction::AgentWindow(action) => {
                if let Err(e)=tools.window_action(action){
                    eprintln!("Agent window action refused: {e:#}");
                    bridge::window_problem(u,refusal(&e).into());
                }
                return;
            },
            ui::UiAction::AgentNotice(action) => {
                let connect = matches!(action, ui::agent_notice::AgentNoticeAction::ConnectT3 | ui::agent_notice::AgentNoticeAction::ConnectT3Notice { .. });
                let ids = match &action {
                    ui::agent_notice::AgentNoticeAction::Answer { request_id, .. } => vec![request_id.clone()],
                    ui::agent_notice::AgentNoticeAction::ConnectT3Notice { id } => vec![id.clone()],
                    _ => tools.mcp_actions.workers.lock().unwrap().as_ref().map(|w|bridge::connection_notice_ids(&w.client)).unwrap_or_else(||vec!["t3-connect-expiry:unconnected".into(),"t3-connect-401:unconnected".into()]),
                };
                if let Err(e)=tools.notice_action(action){
                    // The island shows a calm line the card understands; the error itself goes to the log.
                    eprintln!("Agent notice action refused: {e:#}");
                    use ui::agent_notice::NoticeOutcome as O;
                    let outcome = match (connect, refusal(&e)) {
                        (true, AGENT_OFF) => O::T3NeedsAgent,
                        (true, _) => O::T3ConnectionFailed,
                        (false, _) => O::QuestionUnavailable,
                    };
                    bridge::notice_outcomes(u, ids, outcome);
                }
                return;
            },
            // ---- Night 1111 [input]: a secret from the composer's lock (bug note 2026-11-10T16-30-03): kept in a
            // 0600 file, and the agent gets only its path, as Toby's typed message (`secrets.rs`). Never logged.
            ui::UiAction::Secret(secret) => {
                match secrets::keep(&heimdall_home::data_dir(), &secret, &secrets::now_stamp()) {
                    Ok(path) => {
                        let text = secrets::reference(&path);
                        if let Err(e) = tools.window_action(ui::AgentWindowAction::Send { text, steer: false }) {
                            eprintln!("Secret kept at {}; the agent was not told: {e:#}", path.display());
                            bridge::window_problem(u, refusal(&e).into());
                        }
                    }
                    Err(e) => eprintln!("Secret not kept: {e:#}"),
                }
                return;
            },
            ui::UiAction::FastRead(result) => {
                fast_read::finish(tools.clone(), result);
                return;
            },
            // Promised files dropped onto the notch (drop_reserve.rs): the place is promised here, before the live loop
            // hears of it, and the files go straight to the worker waiting for them, so they never wait on the live
            // loop. They never become a drop of their own: late, they are said on the island; only a promise Loki's
            // private mode let go hands them to the live loop as the drop they are.
            ui::UiAction::DropPromised { at_ms } => drop_reserve::promises().promise(at_ms, std::time::Instant::now()),
            ui::UiAction::PromisedFiles(d) => {
                match drop_reserve::promises().fulfil(&d) {
                    drop_reserve::Fulfil::Taken => {},
                    drop_reserve::Fulfil::Late => drop_reserve::notice(Some(u), drop_reserve::TOO_LATE),
                    drop_reserve::Fulfil::Ordinary => { let _ = tx.send(ui::UiAction::Dropped(d)); },
                }
                return;
            },
            ui::UiAction::UpdateRow => {
                updates::row_clicked();
                return;
            },
            ui::UiAction::InstallUpdate => {
                updates::install_clicked();
                return;
            },
            ui::UiAction::SetDryRun(off) => { tools.menu_intent(StopReason::Agent, !off); },
            ui::UiAction::SetListening(on) => { tools.menu_intent(StopReason::Heimdall, on); },
            // Setup's Allow All turns Heimdall on at the click, before its permission dialogs: an Off clicked
            // while they are up is newer. Their completion (RequestSystemAudio) carries no intent.
            ui::UiAction::SetupAllowed => { tools.menu_intent(StopReason::Heimdall, true); },
            ui::UiAction::Quit => { tools.agent_enabled.intent(StopReason::Quit, false); },
            _ => {},
        }
        let quit = matches!(action, ui::UiAction::Quit);
        if tx.send(action).is_err() && quit {
            u.send(ui::UiUpdate::Terminate);
        }
    }
}
#[cfg(test)]
#[path = "main_tests/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "main_tests/permission_transition_tests.rs"]
mod permission_transition_tests;

#[cfg(test)]
#[path = "main_tests/immediate_off_tests.rs"]
mod immediate_off_tests;

#[cfg(test)]
#[path = "main_tests/stop_interleaving_tests.rs"]
mod stop_interleaving_tests;

#[cfg(test)]
#[path = "main_tests/settings_intent_tests.rs"]
mod settings_intent_tests;

#[cfg(test)]
#[path = "main_tests/agent_ui_tests.rs"]
mod agent_ui_tests;

#[cfg(test)]
#[path = "main_tests/quit_capture_tests.rs"]
mod quit_capture_tests;

#[cfg(test)]
#[path = "main_tests/app_card_routing_tests.rs"]
mod app_card_routing_tests;
