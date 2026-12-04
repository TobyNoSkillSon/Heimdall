//! `heimdall --mcp-lab --data-dir DIR [--minutes N]`: Heimdall's MCP server on an isolated lab profile, for an outside
//! agent's end-to-end test (MCP rebuild, night 19–20 Nov; "make sure that everything works as
//! it's supposed to").
//!
//! The server is the real one: the relay's scoped server (`McpServer::start_scoped`) with the main catalog, its
//! validation, fitting, result cap, `more` cursors and errors, reached through the real stdio proxy
//! (`heimdall-emergency --data-dir DIR mcp`). The grant file names thread `pending`; the tester writes the agent's T3
//! thread id into `DIR/emergency/connection.json` once T3 has started it (the proxy waits up to 20 s for that).
//!
//! What runs for real on the lab profile: scheduled wakes (`DIR/agent/wakes.sqlite`; nothing fires them), islands and
//! the plan (`DIR/islands/…`), `look` (a read-only screenshot through `screencapture`, only when this process may
//! already record the screen: `CGPreflightScreenCaptureAccess`, so no permission prompt ever appears). What is
//! recorded instead of done: speech (`DIR/lab/speech.log`, nothing aloud), question cards (`DIR/lab/cards/`), tasks
//! (`DIR/lab/tasks/`: a T3 task is not started, it is written down and reported as started). A viewer island is
//! checked by the lab viewer below (its file and the page's local resources), never shown: no window opens. Every
//! other tool answers that the lab does not serve it. No audio, capture stream, hotkey, Keychain or T3 connection.
use agent::delivery::{DeliveryGate, DeliveryPermit};
use agent::mcp::{Allow, McpServer, Scope, ScopedTools, ToolHost, UnavailableArchive};
use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex},
    time::Duration,
};

/// The longest a lab instance runs (`--minutes`, default 60).
pub const MAX_MINUTES: u64 = 24 * 60;

pub struct LabHost {
    data: PathBuf,
    islands: Arc<crate::islands::Host>,
    wakes: agent::wakes::Wakes,
    speech: AtomicU64,
    log: Mutex<()>,
}

impl LabHost {
    pub fn new(data: &Path) -> Result<LabHost> {
        let root = crate::islands::files::Root(data.join("islands-root"));
        root.ensure()?;
        // The lab viewer stands in for the helper: it reports what it checked (`lab_viewer`).
        std::fs::write(root.pid(), std::process::id().to_string())?;
        std::fs::create_dir_all(data.join("lab/cards"))?;
        std::fs::create_dir_all(data.join("lab/tasks"))?;
        Ok(LabHost {
            data: data.to_path_buf(),
            islands: Arc::new(crate::islands::Host::new(root, Some(data.join("islands-root/bindings.json")))),
            wakes: agent::wakes::Wakes::open(&data.join("agent/wakes.sqlite"))?,
            speech: AtomicU64::new(0),
            log: Mutex::new(()),
        })
    }
    fn append(&self, file: &str, line: &str) -> Result<()> {
        use std::io::Write;
        let _g = self.log.lock().unwrap_or_else(|e| e.into_inner());
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(self.data.join("lab").join(file))?;
        writeln!(f, "{} {line}", chrono::Local::now().format("%H:%M:%S"))?;
        Ok(())
    }
    fn wait(&self) -> crate::islands::tools::LoadWait {
        crate::islands::tools::LoadWait { timeout: Duration::from_millis(1500), poll: Duration::from_millis(50), helper_running: |_| true, all_hidden: crate::islands::visibility::hidden, show_all: || crate::islands::visibility::set(false), dark: || None }
    }
}

#[async_trait]
impl ToolHost for LabHost {
    fn speak(&self, text: &str, language: &str, _permit: &DeliveryPermit) -> Result<u64> {
        let id = self.speech.fetch_add(1, Ordering::Relaxed) + 1;
        self.append("speech.log", &format!("#{id} [{language}] {text}"))?;
        // ---- t3native ---- the lab profile keeps Heimdall T3's journal as the app does: what was said, never aloud.
        #[cfg(feature = "relay-only")]
        heimdall_journal::hook::spoken(&format!("lab-{}-{id}", std::process::id()), text, language, "lab");
        Ok(id)
    }
    async fn look(&self, app: Option<&str>, _permit: &DeliveryPermit) -> Result<Value> {
        if let Some(app) = app { bail!("HOST_UNAVAILABLE: the lab never brings an app forward ({app}); call look without app for the screen as it is") }
        screenshot(&self.data.join("lab/look.jpg"))
    }
    async fn screen_frames(&self, _query: Value, _permit: &DeliveryPermit) -> Result<Value> {
        bail!("CAPTURE_UNAVAILABLE: the lab has no screen archive; call look without at for the screen now")
    }
    async fn action(&self, name: &str, args: Value, action_id: &str, _permit: &DeliveryPermit) -> Result<String> {
        let h = &self.islands;
        match name {
            "islands_put" => crate::islands::tools::put(h, &args),
            "islands_view" => crate::islands::tools::view_with(h, &args, &self.wait()),
            "islands_remove" => crate::islands::tools::remove(h, &args),
            "islands_list" => crate::islands::list::list(h),
            "plan_edit" => crate::islands::tools::plan_edit(h, &args),
            "schedule_wake" | "list_wakes" | "cancel_wake" => agent::wakes::tool(&self.wakes, name, &args, action_id),
            "ask" => {
                let items = agent::actions::parse_ask(&args)?;
                let id = format!("ask-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
                let questions: Vec<&str> = items.iter().map(|i| i.question.as_str()).collect();
                std::fs::write(self.data.join(format!("lab/cards/{id}.json")), serde_json::to_vec_pretty(&json!({"request_id": id, "args": args}))?)?;
                self.append("cards.log", &format!("{id} {}", questions.join(" | ")))?;
                Ok(format!("Question pending: request_id {id}. Their click arrives at once; when they talk to you instead, the card stays open, and you call ask_close once their words answer it."))
            }
            "ask_close" => Ok(format!("Closed card {} with their answer.", args["request_id"].as_str().unwrap_or("?"))),
            "delegate_task" => {
                let id = format!("lab-task-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
                std::fs::write(self.data.join(format!("lab/tasks/{id}.json")), serde_json::to_vec_pretty(&json!({"taskId": id, "args": args}))?)?;
                self.append("tasks.log", &format!("{id} {}", args["title"].as_str().unwrap_or("")))?;
                Ok(format!("Started task {id} ('{}') on Claude Opus 5.5 (lab: recorded, not run). Its final reply arrives as a notice: end your turn.", args["title"].as_str().unwrap_or("")))
            }
            "task_status" => match args["taskId"].as_str() {
                Some(id) if self.data.join(format!("lab/tasks/{id}.json")).exists() => Ok(format!("{id}: working (lab: recorded, not run).")),
                Some(id) => bail!("TASK_NOT_FOUND: no task {id}; task_status without taskId lists yours"),
                None => {
                    let mut ids: Vec<String> = std::fs::read_dir(self.data.join("lab/tasks"))?.flatten()
                        .filter_map(|e| e.path().file_stem().and_then(|s| s.to_str()).map(str::to_owned)).collect();
                    ids.sort();
                    Ok(if ids.is_empty() { "No tasks.".into() } else { ids.iter().map(|i| format!("{i} · working")).collect::<Vec<_>>().join("\n") })
                }
            },
            other => bail!("HOST_UNAVAILABLE: the lab instance does not serve {other}; it serves speak, look, ask, islands, plan_edit, wakes and tasks"),
        }
    }
}

/// The screen now as a JPEG image block and its size line, through `screencapture`, only when this process may
/// already record the screen (no prompt: `CGPreflightScreenCaptureAccess` never asks).
fn screenshot(file: &Path) -> Result<Value> {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" { fn CGPreflightScreenCaptureAccess() -> bool; }
    // SAFETY: a plain query with no arguments.
    if !unsafe { CGPreflightScreenCaptureAccess() } {
        bail!("CAPTURE_UNAVAILABLE: Screen Recording is not granted to this lab process; the user turns it on in System Settings ▸ Privacy & Security ▸ Screen Recording");
    }
    let _ = std::fs::remove_file(file);
    let status = std::process::Command::new("/usr/sbin/screencapture").args(["-x", "-m", "-t", "jpg"]).arg(file).status().context("screencapture")?;
    anyhow::ensure!(status.success() && file.exists(), "CAPTURE_UNAVAILABLE: the screenshot failed; try again in a few seconds");
    // Scaled down for the model, as the live look does (about 1600 px wide).
    let _ = std::process::Command::new("/usr/bin/sips").args(["-Z", "1600"]).arg(file).stdout(std::process::Stdio::null()).status();
    let bytes = std::fs::read(file)?;
    let (w, h) = jpeg_size(&bytes).unwrap_or((0, 0));
    use base64::Engine;
    Ok(json!({"content":[
        {"type":"image","mimeType":"image/jpeg","data":base64::engine::general_purpose::STANDARD.encode(&bytes)},
        {"type":"text","text":format!("Main display, size {w} {h} (for point).")},
    ]}))
}

/// A JPEG's width and height from its first frame header.
fn jpeg_size(b: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    while i + 9 < b.len() {
        if b[i] != 0xFF { return None }
        let marker = b[i + 1];
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if matches!(marker, 0xC0..=0xC3) {
            return Some((u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32, u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32));
        }
        i += 2 + len;
    }
    None
}

/// The lab's stand-in for the islands helper's viewer: for each viewer island it has not checked at its current
/// `updated`, it reads the file and, for HTML, every local `src`/`href` it names, and writes the same load report the
/// helper writes (`islands::tools::loaded_report_path`), marked `lab`. A missing or unreadable resource is a failure.
pub fn lab_viewer_pass(root: &crate::islands::files::Root) {
    let Ok(entries) = std::fs::read_dir(root.islands()) else { return };
    for e in entries.flatten() {
        let Some(o) = crate::islands::files::read_object(&e.path()) else { continue };
        if o.get("preset").and_then(Value::as_str) != Some("viewer") { continue }
        let (Some(id), Some(path), Some(updated)) = (o.get("id").and_then(Value::as_str), o.get("path").and_then(Value::as_str), o.get("updated").and_then(Value::as_f64)) else { continue };
        let report = crate::islands::tools::loaded_report_path(root, id);
        if crate::islands::files::read_object(&report).and_then(|r| r.get("updated").and_then(Value::as_f64)).is_some_and(|u| (u - updated).abs() < 1e-6) { continue }
        let r = check_page(Path::new(path));
        let mut r = r.as_object().cloned().unwrap_or_default();
        r.insert("updated".into(), json!(updated));
        // Night1201 viewer: the lab viewer draws no window, so it never says the page is on screen.
        r.insert("visible".into(), json!(false));
        r.insert("why".into(), json!("the lab profile draws no window"));
        if let Some(dir) = report.parent() { let _ = std::fs::create_dir_all(dir); }
        let _ = std::fs::write(&report, serde_json::to_vec(&Value::Object(r)).unwrap_or_default());
    }
}

/// What the lab viewer finds for one file: readable, its kind, and (HTML) the local resources that are missing.
pub fn check_page(path: &Path) -> Value {
    let kind = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let Ok(bytes) = std::fs::read(path) else { return json!({"ok": false, "kind": kind, "failed": [], "js_errors": 0, "lab": true}) };
    if !matches!(kind.as_str(), "html" | "htm") { return json!({"ok": true, "kind": kind, "failed": [], "js_errors": 0, "lab": true}) }
    let text = String::from_utf8_lossy(&bytes);
    let dir = path.parent().unwrap_or(Path::new("/"));
    let mut failed = vec![];
    for attr in ["src=\"", "href=\"", "src='", "href='"] {
        let quote = attr.chars().last().unwrap();
        for part in text.split(attr).skip(1) {
            let Some(url) = part.split(quote).next() else { continue };
            if url.is_empty() || url.starts_with('#') || url.contains("://") || url.starts_with("data:") || url.starts_with("mailto:") || url.starts_with("javascript:") { continue }
            let clean = url.split(['?', '#']).next().unwrap_or(url).replace("%20", " ");
            let target = if clean.starts_with('/') { PathBuf::from(&clean) } else { dir.join(&clean) };
            if !target.exists() && failed.len() < 5 { failed.push(url.to_string()) }
        }
    }
    json!({"ok": true, "kind": "html", "failed": failed, "js_errors": 0, "lab": true})
}

/// The lab's scoped tools: none of its own; every call goes to `DIR/logs/tools.log` like the live relay's.
struct LabOwn { data: PathBuf }
#[async_trait]
impl ScopedTools for LabOwn {
    fn definitions(&self) -> Vec<Value> { vec![] }
    async fn call(&self, _name: &str, _args: &Value, _permit: &DeliveryPermit) -> Option<Result<String>> { None }
    fn record(&self, name: &str, _args: &Value, result: &std::result::Result<String, String>) {
        let line = match result { Ok(t) => format!("{name} → {}", t.chars().take(300).collect::<String>()), Err(e) => format!("{name} ✗ {e}") };
        eprintln!("mcp-lab: {line}");
    }
    fn tool_log(&self) -> Option<PathBuf> { Some(agent::tool_log::path(&self.data)) }
}

/// Runs the lab until `minutes` pass (or the process is stopped), then removes its grant.
pub fn run(data: &Path, minutes: u64) -> Result<()> {
    let minutes = minutes.clamp(1, MAX_MINUTES);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    rt.block_on(async move {
        let host = Arc::new(LabHost::new(data)?);
        // ---- t3native ---- Heimdall T3's journal on the lab profile (`<data>/journal`, one file a day), with its hooks.
        #[cfg(feature = "relay-only")]
        start_journal(data)?;
        let root = host.islands.root.clone();
        let gate = Arc::new(DeliveryGate::new(true));
        let token = agent::emergency::new_token();
        let scope = Scope { token: token.clone(), allow: Allow::All, own: Arc::new(LabOwn { data: data.to_path_buf() }) };
        let server = McpServer::start_scoped(host, Arc::new(UnavailableArchive), gate, scope).await?;
        agent::emergency::write_connection(data, &server.url, &token, "pending")?;
        eprintln!("mcp-lab: serving {} for {minutes} min; grant {} (thread pending: write the agent's thread id there)", server.url, data.join(agent::emergency::DIR).join("connection.json").display());
        let end = tokio::time::Instant::now() + Duration::from_secs(minutes * 60);
        // Stopped early (Ctrl-C or kill): the grant still goes with it.
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        while tokio::time::Instant::now() < end {
            let r = root.clone();
            let _ = tokio::task::spawn_blocking(move || lab_viewer_pass(&r)).await;
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                _ = term.recv() => break,
                _ = tokio::signal::ctrl_c() => break,
            }
        }
        let _ = agent::emergency::remove_connection(data);
        server.shutdown().await;
        #[cfg(feature = "relay-only")]
        heimdall_journal::hook::flush(Duration::from_secs(5));
        anyhow::Ok(())
    })
}

/// ---- t3native ---- Opens the lab profile's journal and installs the hooks on it, as `journal_t3n::attach` does in the
/// app (without the T3 capture: the lab has no T3). Says where the day files go.
#[cfg(feature = "relay-only")]
fn start_journal(data: &Path) -> Result<()> {
    crate::record::open(data)?;
    let images = Arc::new(heimdall_journal::images::DirImages(data.join("journal/images")));
    heimdall_journal::hook::install_for(Some(data), crate::record::sink(), images);
    heimdall_journal::hook::notice(&format!("lab-start-{}", std::process::id()), "mcp-lab", "Heimdall lab profile started");
    eprintln!("mcp-lab: journal at {}", data.join("journal").display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ---- t3native ---- integration 20 Nov: Heimdall T3's lab profile writes a journal day file; lab speech lands in
    /// it as spoken (never aloud).
    #[cfg(feature = "relay-only")]
    #[test]
    fn heimdall_t3s_lab_profile_writes_a_journal_day_file() {
        let d = tempfile::tempdir().unwrap();
        start_journal(d.path()).unwrap();
        let host = LabHost::new(d.path()).unwrap();
        let gate = Arc::new(DeliveryGate::new(true));
        host.speak("Journal check.", "en", &gate.permit().unwrap()).unwrap();
        assert!(heimdall_journal::hook::flush(Duration::from_secs(5)));
        // `<data>/journal/YYYY/MM/DD.jsonl`.
        let day = heimdall_journal::reader::day_path(&d.path().join("journal"), heimdall_journal::wall_ms());
        let text = std::fs::read_to_string(&day).unwrap_or_else(|e| panic!("{}: {e}", day.display()));
        assert!(text.contains("Journal check.") && text.contains("\"spoken\"") && text.contains("lab profile started"), "{text}");
    }

    /// The lab viewer reports a page's missing local resources and nothing for one that is whole.
    #[test]
    fn the_lab_viewer_names_missing_resources() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.png"), b"x").unwrap();
        std::fs::write(d.path().join("page.html"), "<img src=\"a.png\"><audio src=\"../sound/b.mp3\"></audio><a href=\"https://x.y\">x</a><a href=\"#top\">t</a>").unwrap();
        let r = check_page(&d.path().join("page.html"));
        assert_eq!((r["ok"].clone(), r["failed"].clone()), (json!(true), json!(["../sound/b.mp3"])));
        assert_eq!(check_page(&d.path().join("gone.html"))["ok"], false);
    }

    /// End to end on a lab profile: islands_view through the real islands host answers from the lab viewer's report,
    /// a wake is set in the lab store, a card and a task are written down, speech goes to a file.
    #[cfg_attr(feature = "public", ignore = "personal edition: the owner's wording and labels (public says the user)")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_lab_host_answers_the_six_jobs_without_a_window() {
        let d = tempfile::tempdir().unwrap();
        let host = Arc::new(LabHost::new(d.path()).unwrap());
        let gate = Arc::new(DeliveryGate::new(true));
        let p = gate.permit().unwrap();
        assert_eq!(host.speak("Hello from the lab.", "en", &p).unwrap(), 1);
        assert!(std::fs::read_to_string(d.path().join("lab/speech.log")).unwrap().contains("#1 [en] Hello from the lab."));
        let page = d.path().join("report.html");
        std::fs::write(&page, "<h1>Report</h1>").unwrap();
        let root = host.islands.root.clone();
        let viewer = std::thread::spawn(move || for _ in 0..40 { lab_viewer_pass(&root); std::thread::sleep(Duration::from_millis(25)) });
        let shown = host.action("islands_view", json!({"path": page.to_string_lossy()}), "op-1", &p).await.unwrap();
        viewer.join().unwrap();
        assert_eq!(shown, "'report' loaded but not visible: the lab profile draws no window. Call islands_view again, or tell User it is not on screen.");
        let wake = host.action("schedule_wake", json!({"in_minutes": 5, "message": "check"}), "op-2", &p).await.unwrap();
        assert!(wake.starts_with("Wake wake-"), "{wake}");
        let asked = host.action("ask", json!({"questions":[{"question":"Which one?","options":["A","B"]}]}), "op-3", &p).await.unwrap();
        assert!(asked.starts_with("Question pending: request_id ask-"), "{asked}");
        let task = host.action("delegate_task", json!({"title":"Say ok","task":"Reply ok."}), "op-4", &p).await.unwrap();
        let id = task.split_whitespace().nth(2).unwrap();
        assert!(host.action("task_status", json!({"taskId": id}), "op-5", &p).await.unwrap().contains("working"));
        assert!(host.action("computer", json!({}), "op-6", &p).await.unwrap_err().to_string().starts_with("HOST_UNAVAILABLE"));
    }
}
