//! Stateless Streamable HTTP MCP, loopback only and bearer authenticated.
use crate::{
    delivery::{DeliveryGate, DeliveryPermit},
};
use anyhow::Result;
use async_trait::async_trait;
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::sync::Arc;
#[async_trait]
pub trait TranscriptSearch: Send + Sync {
    async fn timeline(&self, _query: Value, _permit: &DeliveryPermit) -> Result<Value> {
        anyhow::bail!("INDEX_UNAVAILABLE: timeline index is not available; retry after indexing")
    }
    /// A `timeline_search` hit handle (`h12`) as its chunk id, while the handle is kept.
    fn resolve_handle(&self, _handle: &str) -> Option<String> {
        None
    }
    async fn chunks(&self, _query: Value, _permit: &DeliveryPermit) -> Result<Value> {
        anyhow::bail!("chunk index is not available yet")
    }
}
pub struct UnavailableArchive;
impl TranscriptSearch for UnavailableArchive {}
#[async_trait]
pub trait ToolHost: Send + Sync {
    fn speak_replay(
        &self,
        text: &str,
        language: &str,
        _action: &str,
        permit: &DeliveryPermit,
    ) -> Result<String> {
        Ok(format!(
            "Speech queued: {}.",
            self.speak(text, language, permit)?
        ))
    }
    /// `speak_replay` with the tool's `now` (night 1115, call speech): said as soon as the user pauses, over other
    /// people on a call. Hosts without call rules ignore it.
    fn speak_replay_now(&self, text: &str, language: &str, action: &str, permit: &DeliveryPermit, now: bool) -> Result<String> {
        let _ = now;
        self.speak_replay(text, language, action, permit)
    }
    async fn screen_frames(&self, _query: Value, _permit: &DeliveryPermit) -> Result<Value> {
        anyhow::bail!("CAPTURE_UNAVAILABLE: screen store is not attached")
    }
    async fn action(
        &self,
        _name: &str,
        _args: Value,
        _action_id: &str,
        _permit: &DeliveryPermit,
    ) -> Result<String> {
        anyhow::bail!("HOST_UNAVAILABLE: action channel is not attached; check the agent")
    }

    /// `computer`: its answer, with the work screen's picture as image content for `open` and `see`.
    async fn computer(&self, args: Value, action_id: &str, permit: &DeliveryPermit) -> Result<Value> {
        Ok(text_result(self.action("computer", args, action_id, permit).await?))
    }

    /// Enqueue speech; never wait for inference/playback. Return the speech job ID.
    fn speak(&self, text: &str, language: &str, permit: &DeliveryPermit) -> Result<u64>;
    /// `look`: bring `app` forward (if given) and return the display Toby is on as image content.
    async fn look(&self, _app: Option<&str>, _permit: &DeliveryPermit) -> Result<Value> {
        anyhow::bail!("CAPTURE_UNAVAILABLE: screen capture is not attached")
    }
}
struct Service {
    host: Arc<dyn ToolHost>,
    archive: Arc<dyn TranscriptSearch>,
    bearer: String,
    authority: String,
    generation: String,
    gate: Arc<DeliveryGate>,
    lifetime: Arc<DeliveryGate>,
    scope: Option<Scope>,
    /// Cut results waiting behind a `more` cursor, oldest first (`cut`).
    more: std::sync::Mutex<Cuts>,
}
/// The rest of results cut at `RESULT_CHARS` (MCP rebuild, 20 Nov: t3_thread_read reached 35.8k characters, plan_edit
/// show 27.8k). Each cut keeps its remainder under a short cursor; the newest `MORE_KEPT` are kept.
/// Cursors carry a random prefix per server (review 20 Nov: a restarted server must never answer an old cursor with
/// another result) and stay readable until pushed out, so a retried `more` still works.
pub struct Cuts { prefix: String, next: u64, kept: std::collections::VecDeque<(String, String)> }
impl Default for Cuts {
    fn default() -> Self { Cuts { prefix: uuid::Uuid::new_v4().simple().to_string()[..6].to_owned(), next: 0, kept: Default::default() } }
}
pub const MORE_KEPT: usize = 32;
impl Cuts {
    /// `text` cut to at most `max` characters at a line (or word) break; the rest is stored and the cut text ends with
    /// the line naming its cursor. Unchanged when it fits.
    pub fn cut(&mut self, text: &str, max: usize) -> String {
        let total = text.chars().count();
        if total <= max { return text.to_owned() }
        let head_end = text.char_indices().nth(max).map_or(text.len(), |(i, _)| i);
        let head = &text[..head_end];
        let at = head.rfind('\n').filter(|&i| i * 2 >= head.len()).or_else(|| head.rfind(' ').filter(|&i| i * 2 >= head.len())).unwrap_or(head_end);
        let (shown, rest) = (&text[..at], text[at..].trim_start_matches(['\n', ' ']));
        self.next += 1;
        let cursor = format!("m{}-{}", self.prefix, self.next);
        self.kept.push_back((cursor.clone(), rest.to_owned()));
        while self.kept.len() > MORE_KEPT { self.kept.pop_front(); }
        format!("{shown}\n[Cut: showing {} of {total} characters. Read on with more {{\"cursor\":\"{cursor}\"}}.]", shown.chars().count())
    }
    /// The next part behind `cursor` (itself cut again when long), or an error saying the cursor is gone.
    pub fn more(&mut self, cursor: &str, max: usize) -> Result<String> {
        let rest = self.kept.iter().find(|(c, _)| c == cursor).map(|(_, r)| r.clone())
            .ok_or_else(|| anyhow::anyhow!("CURSOR_UNKNOWN: no cut result under {cursor} (only the {MORE_KEPT} latest are kept, and none from before Heimdall restarted); call the tool again"))?;
        Ok(self.cut(&rest, max))
    }
}
/// A second server for one outside caller: the relay thread (docs/claude-relay.md, docs/emergency.md). It has its own
/// port and token, serves `allow` of the host's tools plus `own`'s tools, and tells `own` about every call so it
/// enters Heimdall's record. It lives only as long as the grant: shut it down and the token is dead.
pub struct Scope {
    pub token: String,
    pub allow: Allow,
    pub own: Arc<dyn ScopedTools>,
}
/// Which of the host's tools a scoped server serves.
#[derive(Clone, Copy, Debug)]
pub enum Allow {
    /// Every tool the main server has (`mcp_contract::tools()`): the relay acts as Heimdall's agent.
    All,
    /// Only these (none: only `own`'s, the end-only grant after a stand-down).
    Only(&'static [&'static str]),
    /// The main server's tools this rule lets through (a private session's audience, `app::loki::host::loki_allows`).
    Where(fn(&str) -> bool),
}
impl Allow {
    pub fn allows(&self, name: &str) -> bool {
        match self { Self::All => true, Self::Only(names) => names.contains(&name), Self::Where(f) => f(name) }
    }
}
#[async_trait]
pub trait ScopedTools: Send + Sync {
    /// Tool definitions of its own (`tools/list`), beside the allowed host tools.
    fn definitions(&self) -> Vec<Value>;
    /// One of its own tools; `None` when `name` is not one.
    async fn call(&self, name: &str, args: &Value, permit: &DeliveryPermit) -> Option<Result<String>>;
    /// Every call that ran, with its plain-text answer or error.
    fn record(&self, name: &str, args: &Value, result: &std::result::Result<String, String>);
    /// ---- dup1214 ---- `record` with the call's action id (`_meta.heimdallActionId`, else `<generation>:<request id>`):
    /// the same id when a call is replayed, its own for every other call, whatever its words. The relay's `speak`
    /// names it so the chat shows one row per call (`chat_history::speak_call`).
    fn record_action(&self, name: &str, args: &Value, result: &std::result::Result<String, String>, _action: &str) {
        self.record(name, args, result)
    }
    /// Where each call is logged as one line (`tool_log::record`, the file Pi's calls go to): the relay's calls never
    /// pass through Pi's events (bug note 2026-11-05T02-53-27-4). `None`: not logged.
    fn tool_log(&self) -> Option<std::path::PathBuf> { None }
}
pub struct McpServer {
    pub url: String,
    pub token: String,
    lifetime: Arc<DeliveryGate>,
    task: Option<tokio::task::JoinHandle<()>>,
}
impl McpServer {
    pub async fn start(
        host: Arc<dyn ToolHost>,
        archive: Arc<dyn TranscriptSearch>,
        gate: Arc<DeliveryGate>,
    ) -> Result<Self> {
        Self::serve(host, archive, gate, None).await
    }
    /// The scoped server (`Scope`): `url` and `token` are the scope's.
    pub async fn start_scoped(host: Arc<dyn ToolHost>, archive: Arc<dyn TranscriptSearch>, gate: Arc<DeliveryGate>, scope: Scope) -> Result<Self> {
        Self::serve(host, archive, gate, Some(scope)).await
    }
    async fn serve(host: Arc<dyn ToolHost>, archive: Arc<dyn TranscriptSearch>, gate: Arc<DeliveryGate>, scope: Option<Scope>) -> Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/mcp", listener.local_addr()?);
        let token = scope.as_ref().map_or_else(|| uuid::Uuid::new_v4().to_string(), |s| s.token.clone());
        let lifetime = Arc::new(DeliveryGate::new(true));
        let serving = lifetime.permit()?;
        let service = Arc::new(Service {
            host,
            archive,
            bearer: format!("Bearer {token}"),
            authority: listener.local_addr()?.to_string(),
            generation: uuid::Uuid::new_v4().to_string(),
            gate,
            lifetime: lifetime.clone(),
            scope,
            more: Default::default(),
        });
        let router = Router::new()
            .route("/mcp", post(request))
            .layer(axum::extract::DefaultBodyLimit::max(
                crate::mcp_contract::REQUEST_BYTES,
            ))
            .with_state(service);
        let task = tokio::spawn(async move {
            // Own every HTTP/1 connection instead of axum::serve's detached tasks.
            // HTTP/1 is the existing stateless MCP transport (no upgrades).
            let mut connections = tokio::task::JoinSet::new();
            let cancelled = serving.cancelled();
            tokio::pin!(cancelled);
            loop {
                tokio::select! {
                    biased;
                    _ = &mut cancelled => break,
                    _ = connections.join_next(), if !connections.is_empty() => {},
                    accepted = listener.accept() => {
                        let Ok((socket, _)) = accepted else { break; };
                        if connections.len() >= 16 { drop(socket); continue; }
                        let service = hyper_util::service::TowerToHyperService::new(router.clone());
                        connections.spawn(async move {
                            let _ = tokio::time::timeout(std::time::Duration::from_secs(75), hyper::server::conn::http1::Builder::new()
                                .serve_connection(hyper_util::rt::TokioIo::new(socket), service)).await;
                        });
                    }
                }
            }
            drop(listener);
            connections.abort_all();
            while connections.join_next().await.is_some() {}
        });
        Ok(Self {
            url,
            token,
            lifetime,
            task: Some(task),
        })
    }
    pub async fn shutdown(mut self) {
        // Revoke tool commits and response polls synchronously, then join sockets.
        self.lifetime
            .store(false, std::sync::atomic::Ordering::Release);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}
impl Drop for McpServer {
    fn drop(&mut self) {
        self.lifetime
            .store(false, std::sync::atomic::Ordering::Release);
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}
pub use crate::mcp_contract::{tools, PROTOCOL};
/// `output: "frames"`: one archived screen frame per hit (the first four), each after its metadata line, within the
/// image budget. A hit without a frame says so in one line.
async fn timeline_frames(s: &Service, page: &Value, result: &mut Value, permit: &DeliveryPermit) {
    let mut images = 0;
    for hit in page["hits"].as_array().into_iter().flatten().take(4) {
        let handle = hit["h"].as_str().unwrap_or("?");
        let mut frame = match s.host.screen_frames(json!({"at": hit["start"], "quality": "preview"}), permit).await {
            Ok(f) => f,
            Err(e) => { push_text(result, &format!("[{handle}] no frame: {}", e.to_string().chars().take(160).collect::<String>())); continue; }
        };
        crate::plain::result_blocks(&mut frame, "screen_frames", &chrono::Local);
        let blocks = frame["content"].as_array().cloned().unwrap_or_default();
        let bytes: usize = blocks.iter().filter_map(|b| b["data"].as_str()).map(str::len).sum();
        if images + bytes > crate::mcp_contract::IMAGE_BYTES { push_text(result, &format!("[{handle}] frame left out: image budget")); break; }
        images += bytes;
        let content = result["content"].as_array_mut().unwrap();
        for mut b in blocks {
            if let Some(t) = b["text"].as_str() { b["text"] = json!(format!("[{handle}] {t}")); }
            content.push(b);
        }
    }
}
/// `output: "clip"`: one archive clip around the best hit, widened to the other hits within ten minutes of it.
async fn timeline_clip(s: &Service, page: &Value, result: &mut Value, op: &str, permit: &DeliveryPermit) {
    let time = |v: &Value| v.as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok());
    let hits = page["hits"].as_array().cloned().unwrap_or_default();
    let Some(top) = hits.first().and_then(|h| time(&h["start"])) else { return push_text(result, "No hits to clip.") };
    let near: Vec<&Value> = hits.iter().filter(|h| time(&h["start"]).is_some_and(|t| (t - top).num_seconds().abs() <= 600)).collect();
    let start = near.iter().filter_map(|h| time(&h["start"])).min().unwrap() - chrono::Duration::seconds(5);
    let end = near.iter().filter_map(|h| time(&h["end"]).or(time(&h["start"]))).max().unwrap() + chrono::Duration::seconds(5);
    let window = json!({"start": start.to_rfc3339(), "end": end.to_rfc3339()});
    let text = match crate::mcp_contract::validate_tool("archive_clip", &window) {
        Ok(()) => s.host.action("archive_clip", window, op, permit).await.unwrap_or_else(|e| format!("Clip failed: {e}")),
        Err(e) => format!("Clip failed: {e}"),
    };
    push_text(result, &text);
}
/// Zero-allocation byte counter for `serde_json::to_writer`, matching `serde_json::to_vec(&v)?.len()` byte for byte.
struct CountingWriter(usize);
impl std::io::Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}
fn json_byte_len(v: &Value) -> Result<usize> {
    let mut counter = CountingWriter(0);
    serde_json::to_writer(&mut counter, v)?;
    Ok(counter.0)
}

/// Tools that take a timeline id take a `timeline_search` handle too (token diet, 26 Oct): `screen_frames.chunk_id`,
/// `taste_note.lines` and an island notice's image `archive_id` get the full id before validation. Unknown handles
/// pass unchanged (and fail as an unknown id would). Copy-on-write: avoids cloning `args` when nothing rewrites.
fn resolve_handles_cow<'a>(archive: &dyn TranscriptSearch, name: &str, args: &'a Value) -> Cow<'a, Value> {
    let is_handle = |v: &Value| v.as_str().is_some_and(|s| s.len() > 1 && s.starts_with('h') && s[1..].bytes().all(|b| b.is_ascii_digit()));
    let needs_toby_rename = args.as_object().is_some_and(|m| !m.contains_key("owner_asked") && m.contains_key("toby_asked"));
    let mut single_chunk: Option<String> = None;
    let mut taste_updates: Vec<(usize, String)> = Vec::new();
    let mut notice_archive: Option<String> = None;
    match name {
        "screen_frames" | "look" => {
            if let Some(h) = args.get("chunk_id").filter(|v| is_handle(v)).and_then(Value::as_str) {
                single_chunk = archive.resolve_handle(h);
            }
        }
        "taste_note" => {
            if let Some(lines) = args.get("lines").and_then(Value::as_array) {
                for (i, v) in lines.iter().enumerate() {
                    if is_handle(v) {
                        if let Some(id) = archive.resolve_handle(v.as_str().unwrap()) {
                            taste_updates.push((i, id));
                        }
                    }
                }
            }
        }
        "island_notice" => {
            if let Some(h) = args.get("detail").and_then(|d| d.get("archive_id")).filter(|v| is_handle(v)).and_then(Value::as_str) {
                notice_archive = archive.resolve_handle(h);
            }
        }
        _ => {}
    }
    if single_chunk.is_none() && taste_updates.is_empty() && notice_archive.is_none() && !needs_toby_rename {
        return Cow::Borrowed(args);
    }
    let mut out = args.clone();
    // `get_mut`, never indexing: indexing a missing key would add it as null and fail validation.
    if let Some(id) = single_chunk {
        if let Some(v) = out.get_mut("chunk_id") { *v = json!(id); }
    }
    if !taste_updates.is_empty() {
        if let Some(lines) = out.get_mut("lines").and_then(Value::as_array_mut) {
            for (i, id) in taste_updates {
                if let Some(slot) = lines.get_mut(i) { *slot = json!(id); }
            }
        }
    }
    if let Some(id) = notice_archive {
        if let Some(v) = out.get_mut("detail").and_then(|d| d.get_mut("archive_id")) { *v = json!(id); }
    }
    // `owner_asked` was `toby_asked` before 14 Nov: a session or relay prompt from an older build still passes it.
    if needs_toby_rename {
        if let Some(map) = out.as_object_mut().filter(|m| !m.contains_key("owner_asked")) {
            if let Some(words) = map.remove("toby_asked") { map.insert("owner_asked".into(), words); }
        }
    }
    Cow::Owned(out)
}
#[cfg(test)]
fn resolve_handles(archive: &dyn TranscriptSearch, name: &str, args: &Value) -> Value {
    resolve_handles_cow(archive, name, args).into_owned()
}
/// One tool call, validated and gated: the main server's and the scoped one's shared path.
async fn dispatch(s: &Service, name: &str, args: &Value, action: &str, permit: &DeliveryPermit) -> Result<Value> {
    // A title too long is shortened and a time without offset read as local, not refused.
    let (fitted, fit_notes) = crate::mcp_contract::fit_args_cow(name, args);
    let args = fitted.as_ref();
    // ---- end lane T fit ----
    crate::mcp_contract::validate_tool(name, args)
        .map_err(|e| anyhow::anyhow!("INVALID_ARGUMENT: {e}"))?;
    // A state write admitted now runs to its end even if Agent turns off during it; its answer is still withheld after Off, like every other result.
    let write = crate::mcp_contract::writes_state(name).then(|| s.gate.crucial_write(&permit)).transpose()?;
    let tool_permit = write.as_ref().map_or(permit, |w| w.permit());
    permit
        .run(async {
            let result = match name {
                "speak" => text_result(s.host.speak_replay_now(
                    args["text"].as_str().unwrap(),
                    args["language"].as_str().unwrap_or("en"),
                    &action,
                    &permit,
                    args["now"].as_bool().unwrap_or(false),
                )?),
                "screen_frames" => {
                    s.host.screen_frames(args.clone(), &permit).await?
                }
                "timeline_search" => {
                    let mut query = args.clone();
                    let output = query.as_object_mut().unwrap().remove("output");
                    if output.as_ref().is_some_and(|o| o == "full") { query["output"] = json!("full"); }
                    let page = s.archive.timeline(query, &permit).await?;
                    let mut result = text_result(&page);
                    match output.as_ref().and_then(Value::as_str) {
                        Some("frames") => timeline_frames(&s, &page, &mut result, &permit).await,
                        Some("clip") => timeline_clip(&s, &page, &mut result, &action, tool_permit).await,
                        _ => {}
                    }
                    result
                }
                // screen_frames merged into look (20 Nov): at or chunk_id reads the archive.
                "look" if args.get("at").is_some() || args.get("chunk_id").is_some() => {
                    let mut frames = args.clone();
                    frames.as_object_mut().unwrap().remove("app");
                    s.host.screen_frames(frames, &permit).await?
                }
                "look" => s.host.look(args["app"].as_str(), &permit).await?,
                "computer" => s.host.computer(args.clone(), &action, tool_permit).await?,
                "more" => text_result(s.more.lock().unwrap().more(args["cursor"].as_str().unwrap(), crate::mcp_contract::RESULT_CHARS)?),
                _ => text_result(
                    s.host.action(name, args.clone(), &action, tool_permit).await?,
                ),
            };
            // tool-output: every tool answers in plain lines, never raw JSON (plain.rs).
            let mut result = result;
            if !fit_notes.is_empty() { push_text(&mut result, &fit_notes.join(" ")) } // lane T fit
            crate::plain::result_blocks(&mut result, if name == "look" && (args.get("at").is_some() || args.get("chunk_id").is_some()) { "screen_frames" } else { name }, &chrono::Local);
            if name != "more" { cap_text(&mut result, &s.more); }
            // Every image leaves labelled from its own bytes (20 Oct: a JPEG labelled PNG
            // poisoned the conversation; `history`).
            crate::history::normalize_tool_images(&mut result);
            let bytes = json_byte_len(&result)?;
            anyhow::ensure!(
                bytes
                    <= crate::mcp_contract::IMAGE_BYTES
                        + crate::mcp_contract::TEXT_BYTES,
                "OUTPUT_TOO_LARGE: narrow the request or use a continuation"
            );
            Ok(result)
        })
        .await
}
/// A call on the scoped server: its own tools, or an allowed host tool on the shared path; anything else is not there.
/// Every call that reaches it, refused ones included, is one line in the scope's tool log.
async fn scoped_call(s: &Service, p: &Value, id: &Value, permit: &DeliveryPermit) -> std::result::Result<Value, (i64, String)> {
    let started = std::time::Instant::now();
    let answer = scoped_answer(s, p, id, permit).await;
    let scope = s.scope.as_ref().unwrap();
    if let Some(log) = scope.own.tool_log() {
        let name = p["name"].as_str().unwrap_or("?");
        let empty = Value::Object(serde_json::Map::new());
        let args = if p["arguments"].is_null() { &empty } else { &p["arguments"] };
        let err_val;
        let result = match &answer {
            Ok(v) => v,
            Err((_, why)) => {
                err_val = json!({"isError":true,"content":[{"type":"text","text":why}]});
                &err_val
            }
        };
        crate::tool_log::record(&log, crate::now_ms(), name, started.elapsed().as_millis() as u64, args, result);
    }
    answer
}
async fn scoped_answer(s: &Service, p: &Value, id: &Value, permit: &DeliveryPermit) -> std::result::Result<Value, (i64, String)> {
    let scope = s.scope.as_ref().unwrap();
    let name = p["name"].as_str().unwrap_or("");
    let empty = Value::Object(serde_json::Map::new());
    let args = if p["arguments"].is_null() { &empty } else { &p["arguments"] };
    let action = p["_meta"]["heimdallActionId"].as_str().filter(|a| !a.is_empty() && a.len() <= 128).map(str::to_owned).unwrap_or_else(|| format!("{}:{id}", s.generation));
    let answer: Result<String> = match scope.own.call(name, args, permit).await {
        Some(r) => r,
        // A host tool answers in full, its images included (the CLI writes them to files).
        None if scope.allow.allows(name) && crate::mcp_contract::known(name) => {
            let resolved = resolve_handles_cow(&*s.archive, name, args);
            let result = dispatch(s, name, resolved.as_ref(), &action, permit).await.map_err(|e| e.to_string().chars().take(1024).collect::<String>());
            let text = result.as_ref().map(|v| v["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n")).map_err(Clone::clone);
            scope.own.record_action(name, args, &text, &action);
            return Ok(match result { Ok(v) => v, Err(e) => json!({"isError":true,"content":[{"type":"text","text":e}]}) });
        }
        None if !crate::mcp_contract::known(name) => return Ok(json!({"isError":true,"content":[{"type":"text","text":crate::mcp_contract::unknown_tool(name)}]})),
        None => return Err((-32602, format!("{name} is not available to this agent"))),
    };
    let answer = answer.map_err(|e| e.to_string().chars().take(1024).collect::<String>());
    scope.own.record_action(name, args, &answer, &action);
    Ok(match answer {
        Ok(text) => text_result(text),
        Err(e) => json!({"isError":true,"content":[{"type":"text","text":e}]}),
    })
}
/// Every text block of a result together kept under `RESULT_CHARS`: the text is joined, cut once, and the rest put
/// behind a `more` cursor. Images are untouched (their own budget).
fn cap_text(result: &mut Value, cuts: &std::sync::Mutex<Cuts>) {
    let Some(content) = result["content"].as_array_mut() else { return };
    let total: usize = content.iter().filter_map(|c| c["text"].as_str()).map(|t| t.chars().count()).sum();
    if total <= crate::mcp_contract::RESULT_CHARS { return }
    // With images, each text block labels the image beside it: cut only a block that is itself too long.
    if content.iter().any(|c| !c["text"].is_string()) {
        for c in content.iter_mut() {
            if let Some(t) = c["text"].as_str().filter(|t| t.chars().count() > crate::mcp_contract::RESULT_CHARS).map(str::to_owned) {
                c["text"] = json!(cuts.lock().unwrap().cut(&t, crate::mcp_contract::RESULT_CHARS));
            }
        }
        return;
    }
    let joined = content.iter().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n");
    let cut = cuts.lock().unwrap().cut(&joined, crate::mcp_contract::RESULT_CHARS);
    let first = content.iter().position(|c| c["text"].is_string()).unwrap();
    let mut i = 0;
    content.retain(|c| { let keep = !c["text"].is_string() || i == first; i += 1; keep });
    let first = content.iter().position(|c| c["text"].is_string()).unwrap();
    content[first]["text"] = json!(cut);
}
fn push_text(result: &mut Value, text: &str) {
    result["content"].as_array_mut().unwrap().push(json!({"type":"text","text":text}));
}
fn text_result(value: impl ToString) -> Value {
    json!({"content":[{"type":"text","text":value.to_string()}]})
}
fn protocol_error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
async fn request(
    State(s): State<Arc<Service>>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Response {
    let Ok(server_permit) = s.lifetime.permit() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if headers.get("authorization").and_then(|h| h.to_str().ok())
        != Some(s.bearer.as_str())
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    // Non-browser bridge only. No browser Origin is authorized.
    if headers.contains_key("origin") {
        return StatusCode::FORBIDDEN.into_response();
    }
    if headers.get("host").and_then(|h| h.to_str().ok()) != Some(s.authority.as_str()) {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    }
    let Ok(agent_permit) = s.gate.permit() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let permit = agent_permit.scoped(server_permit);
    if headers
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .is_none_or(|h| !h.starts_with("application/json"))
    {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    if headers
        .get("accept")
        .and_then(|h| h.to_str().ok())
        .is_none_or(|h| !h.contains("application/json") || !h.contains("text/event-stream"))
    {
        return StatusCode::NOT_ACCEPTABLE.into_response();
    }
    let v: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => {
            return gated_response(
                protocol_error(&Value::Null, -32700, "Parse error: send valid JSON"),
                permit,
            )
        }
    };
    let id = v.get("id").cloned().unwrap_or(Value::Null);
    let method = v["method"].as_str().unwrap_or("");
    let valid = v.is_object()
        && v["jsonrpc"] == "2.0"
        && !method.is_empty()
        && v.as_object()
            .unwrap()
            .keys()
            .all(|k| matches!(k.as_str(), "jsonrpc" | "id" | "method" | "params"))
        && v.get("id")
            .is_none_or(|i| i.as_str().is_some_and(|s| s.len() <= 512) || i.is_i64() || i.is_u64())
        && v.get("params").is_none_or(Value::is_object);
    let body = if !valid {
        protocol_error(&id, -32600, "Invalid Request: use a JSON-RPC 2.0 object")
    } else if method != "initialize"
        && headers
            .get("mcp-protocol-version")
            .and_then(|h| h.to_str().ok())
            != Some(PROTOCOL)
    {
        return StatusCode::BAD_REQUEST.into_response();
    } else if v.get("id").is_none() {
        if method == "notifications/initialized"
            && v.get("params").is_none_or(|p| p.as_object().is_some_and(|p| p.is_empty()))
        {
            return StatusCode::ACCEPTED.into_response();
        }
        return StatusCode::BAD_REQUEST.into_response();
    } else {
        let result: Result<Value, (i64, String)> = match method {
            "initialize" => {
                // Night 1203, persona MCP connect: a client asking for another revision is answered with ours, as the
                // MCP lifecycle says ("the server MUST respond with another protocol version it supports"); the client
                // then goes on with ours or disconnects. An error here refused every Claude Code session: 2.1.333 asks
                // for 2025-11-25, so a persona's tell_heimdall "failed to connect" in every Claude thread since 30 Nov
                // (-32602, seen in Peterson's sessions of 30 Nov, 2 Dec and 3 Dec 00:41).
                if v["params"]["protocolVersion"].is_string()
                    && v["params"]["capabilities"].is_object()
                    && v["params"]["clientInfo"]["name"].is_string()
                    && v["params"]["clientInfo"]["version"].is_string()
                {
                    Ok(
                        json!({"protocolVersion":PROTOCOL,"capabilities":{"tools":{}},"serverInfo":{"name":"heimdall","version":env!("CARGO_PKG_VERSION")}}),
                    )
                } else {
                    Err((
                        -32602,
                        format!(
                            "Unsupported initialization; use protocol {PROTOCOL} and clientInfo"
                        ),
                    ))
                }
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools":match &s.scope {
                None => (*crate::mcp_contract::tools_shared()).clone(),
                Some(scope) => {
                    let shared = crate::mcp_contract::tools_shared();
                    let mut list: Vec<Value> = shared.as_array().unwrap().iter().filter(|t| t["name"].as_str().is_some_and(|n| scope.allow.allows(n))).cloned().collect();
                    list.extend(scope.own.definitions());
                    Value::Array(list)
                }
            }})),
            "tools/call" if s.scope.is_some() => scoped_call(&s, &v["params"], &id, &permit).await,
            "tools/call" => {
                let p = &v["params"];
                let name = p["name"].as_str().unwrap_or("");
                if !crate::mcp_contract::known(name) {
                    Err((-32602, crate::mcp_contract::unknown_tool(name)))
                } else if !p.is_object()
                    || p.as_object()
                        .unwrap()
                        .keys()
                        .any(|k| !matches!(k.as_str(), "name" | "arguments" | "_meta"))
                    || p.get("_meta").is_some_and(|m| !m.is_object())
                    || p["_meta"]
                        .get("heimdallActionId")
                        .is_some_and(|id| id.as_str().is_none_or(|s| s.is_empty() || s.len() > 128))
                {
                    Err((
                        -32602,
                        "tools/call requires name, arguments and optional _meta".into(),
                    ))
                } else {
                    let resolved = resolve_handles_cow(&*s.archive, name, &p["arguments"]);
                    let args = resolved.as_ref();
                    let action = p["_meta"]["heimdallActionId"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("{}:{id}", s.generation));
                    let r = dispatch(&s, name, args, &action, &permit).await;
                    Ok(r.unwrap_or_else(|e|json!({"isError":true,"content":[{"type":"text","text":e.to_string().chars().take(1024).collect::<String>()}]})))
                }
            }
            _ => Err((-32601, "Method not found".into())),
        };
        match result {
            Ok(mut result) => {
                // The edition's wording in what the agent reads (the public one never names the owner).
                let names = crate::identity::current();
                if cfg!(feature = "public") || names.user != crate::identity::DEFAULT_USER {
                    crate::identity::for_agent_json(&mut result, &names);
                }
                json!({"jsonrpc":"2.0","id":id,"result":result})
            }
            Err((code, message)) => protocol_error(&id, code, &message),
        }
    };
    gated_response(body, permit)
}
fn gated_response(body: Value, permit: DeliveryPermit) -> Response {
    let mut response = Json(body).into_response();
    let body = std::mem::replace(response.body_mut(), axum::body::Body::empty());
    *response.body_mut() = axum::body::Body::new(GatedBody { body, permit });
    response
}

/// Check at the actual HTTP body delivery poll, including responses that were
/// ready before Off. Bytes already yielded to HTTP before Off cannot be recalled.
struct GatedBody {
    body: axum::body::Body,
    permit: DeliveryPermit,
}
impl http_body::Body for GatedBody {
    type Data = axum::body::Bytes;
    type Error = axum::Error;
    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let permit = self.permit.clone();
        match permit.with(|| Ok(std::pin::Pin::new(&mut self.body).poll_frame(cx))) {
            Ok(frame) => frame,
            Err(_) => std::task::Poll::Ready(None),
        }
    }
}

#[cfg(test)]
mod delivery_tests {
    use super::*;
    use http_body::Body;
    #[tokio::test]
    async fn ready_response_is_suppressed_at_body_poll_after_server_retirement() {
        let agent = Arc::new(DeliveryGate::new(true));
        let server = Arc::new(DeliveryGate::new(true));
        let permit = agent.permit().unwrap().scoped(server.permit().unwrap());
        let mut body = GatedBody {
            body: axum::body::Body::from("private transcript or pixels"),
            permit,
        };
        server.store(false, std::sync::atomic::Ordering::Release);
        assert!(agent.load(std::sync::atomic::Ordering::Acquire));
        let frame = std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx)).await;
        assert!(frame.is_none());
    }
    #[tokio::test]
    async fn ready_response_is_suppressed_at_body_poll_after_off_on() {
        let gate = Arc::new(DeliveryGate::new(true));
        let permit = gate.permit().unwrap();
        let mut body = GatedBody {
            body: axum::body::Body::from("private transcript or pixels"),
            permit,
        };
        gate.store(false, std::sync::atomic::Ordering::Release);
        gate.store(true, std::sync::atomic::Ordering::Release);
        let frame = std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx)).await;
        assert!(frame.is_none());
    }
}

#[cfg(test)]
mod cut_tests {
    use super::*;
    /// MCP rebuild (20 Nov): a long result is cut at a line under the cap with a cursor; `more` reads on to the end;
    /// a gone cursor says so; image labels stay beside their images.
    #[test]
    fn long_results_are_cut_and_read_on_with_more() {
        let cuts = std::sync::Mutex::new(Cuts::default());
        let text: String = (0..2000).map(|i| format!("line {i} żółw\n")).collect();
        let mut r = json!({"content":[{"type":"text","text":text.clone()}]});
        cap_text(&mut r, &cuts);
        let first = r["content"][0]["text"].as_str().unwrap().to_owned();
        let mut cursor = first.split('"').rev().nth(1).unwrap().to_owned();
        assert!(first.chars().count() < crate::mcp_contract::RESULT_CHARS + 120 && cursor.starts_with('m') && cursor.ends_with("-1"), "{cursor}");
        let mut read = first.split("\n[Cut:").next().unwrap().to_owned();
        let one = cursor.clone();
        loop {
            let part = cuts.lock().unwrap().more(&cursor, crate::mcp_contract::RESULT_CHARS).unwrap();
            match part.split_once("\n[Cut:") {
                Some((body, tail)) => { read.push('\n'); read.push_str(body); cursor = tail.split('"').nth(3).unwrap().to_owned(); }
                None => { read.push('\n'); read.push_str(&part); break }
            }
        }
        assert_eq!(read.trim_end(), text.trim_end(), "nothing lost or repeated");
        assert!(cuts.lock().unwrap().more(&one, 10).is_ok(), "a retried more still reads");
        assert!(cuts.lock().unwrap().more("m000000-1", 10).unwrap_err().to_string().starts_with("CURSOR_UNKNOWN"));
        assert_ne!(Cuts::default().prefix, Cuts::default().prefix, "another server, other cursors");
        let mut with_image = json!({"content":[{"type":"text","text":"[h1] frame"},{"type":"image","data":"AAAA"},{"type":"text","text":text}]});
        cap_text(&mut with_image, &cuts);
        assert_eq!(with_image["content"][0]["text"], "[h1] frame");
        assert_eq!(with_image["content"][1]["type"], "image");
        assert!(with_image["content"][2]["text"].as_str().unwrap().contains("[Cut: showing"));
    }
}

#[cfg(test)]
mod handle_tests {
    use super::*;
    struct Handles;
    #[async_trait::async_trait]
    impl TranscriptSearch for Handles {
        fn resolve_handle(&self, h: &str) -> Option<String> {
            (h == "h3").then(|| "56:text:utterance:session-1:241".to_owned())
        }
    }
    /// Token diet (26 Oct): a handle the search returned works wherever a timeline id is taken.
    #[test]
    fn handles_become_ids_for_tools_that_take_timeline_ids() {
        let id = "56:text:utterance:session-1:241";
        assert_eq!(resolve_handles(&Handles, "screen_frames", &json!({"chunk_id":"h3"}))["chunk_id"], id);
        assert_eq!(resolve_handles(&Handles, "taste_note", &json!({"lines":["h3","session-2:9","h99"]}))["lines"], json!([id, "session-2:9", "h99"]));
        assert_eq!(resolve_handles(&Handles, "island_notice", &json!({"text":"x","detail":{"type":"image","archive_id":"h3"}}))["detail"]["archive_id"], id);
        assert_eq!(resolve_handles(&Handles, "speak", &json!({"text":"h3"}))["text"], "h3", "other tools are untouched");
        assert_eq!(resolve_handles(&Handles, "settings", &json!({"action":"set","toby_asked":"turn yourself off now"})), json!({"action":"set","owner_asked":"turn yourself off now"}), "the old argument name still works");
        for (name, args) in [("screen_frames", json!({})), ("island_notice", json!({"text":"x"})), ("taste_note", json!({"subject":"s"}))] {
            assert_eq!(resolve_handles(&Handles, name, &args), args, "nothing is added to {name}");
        }
    }
}

#[cfg(test)]
mod shared_path_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct CountingHandles(AtomicUsize);
    #[async_trait::async_trait]
    impl TranscriptSearch for CountingHandles {
        fn resolve_handle(&self, h: &str) -> Option<String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            (h == "h7").then(|| "99:text:utterance:s1:7".to_owned())
        }
    }

    struct StubHost {
        actions: std::sync::Mutex<Vec<(String, Value)>>,
    }
    #[async_trait::async_trait]
    impl ToolHost for StubHost {
        fn speak(&self, _text: &str, _language: &str, _permit: &DeliveryPermit) -> Result<u64> {
            Ok(1)
        }
        async fn action(&self, name: &str, args: Value, _action_id: &str, _permit: &DeliveryPermit) -> Result<String> {
            self.actions.lock().unwrap().push((name.to_owned(), args));
            Ok(format!("stub:{name}"))
        }
    }

    struct StubScope {
        recorded: std::sync::Mutex<Vec<String>>,
    }
    #[async_trait::async_trait]
    impl ScopedTools for StubScope {
        fn definitions(&self) -> Vec<Value> {
            vec![json!({"name": "own_ping", "description": "Stub own tool", "inputSchema": {"type": "object", "properties": {}, "required": []}})]
        }
        async fn call(&self, name: &str, _args: &Value, _permit: &DeliveryPermit) -> Option<Result<String>> {
            (name == "own_ping").then(|| Ok("pong".into()))
        }
        fn record(&self, name: &str, _args: &Value, _result: &std::result::Result<String, String>) {
            self.recorded.lock().unwrap().push(name.to_owned());
        }
    }

    static DYNAMIC_ALLOW_FORGET: AtomicBool = AtomicBool::new(false);
    fn dynamic_policy(name: &str) -> bool {
        name == "list_wakes" || (name == "forget_range" && DYNAMIC_ALLOW_FORGET.load(Ordering::Acquire))
    }

    /// Identical-fixture counted comparison for `json_byte_len`, `resolve_handles_cow` and scoped permissions with
    /// zero real side effects: verifies exact byte/output parity, 0 clones on unchanged args, single handle resolution,
    /// and dynamic `Allow::Where` exposure preservation.
    #[tokio::test]
    async fn shared_mcp_path_counts_clones_and_preserves_size_handles_and_scoped_permissions() {
        // 1. Zero-alloc `json_byte_len` matches `serde_json::to_vec` byte for byte, including large image payloads.
        for sample in [
            json!({"content": [{"type": "text", "text": "Plain ASCII"}]}),
            json!({"content": [{"type": "text", "text": "Zażółć gęślą jaźń — \n\"quotes\""}]}),
            json!({"content": [{"type": "image", "mimeType": "image/jpeg", "data": "A".repeat(262_144)}]}),
        ] {
            assert_eq!(json_byte_len(&sample).unwrap(), serde_json::to_vec(&sample).unwrap().len());
        }

        // 2. `resolve_handles_cow`: 0 clones across 100 unchanged calls (frequent + rare tools) vs 100 old clones,
        //    and single handle lookup (never double-resolved) when a handle rewrites.
        let handles = CountingHandles(AtomicUsize::new(0));
        let unchanged: Vec<(&str, Value)> = vec![
            ("delegate_task", json!({"title": "Audit", "task": "x".repeat(32_768)})),
            ("forget_range", json!({"start": "2026-12-15T10:00:00+01:00", "end": "2026-12-15T10:05:00+01:00", "dry_run": true})),
            ("ask_secret", json!({"label": "Token", "reason": "Test"})),
            ("panel", json!({"op": "close", "id": "p1"})),
            ("speak", json!({"text": "h7"})),
            ("screen_frames", json!({"at": "now"})),
            ("taste_note", json!({"subject": "S", "kind": "report", "verdict": "like", "words": "w", "why": "y", "lines": ["session-1:2"]})),
            ("island_notice", json!({"text": "T", "detail": {"type": "text", "text": "Body"}})),
            ("settings", json!({"action": "list"})),
            ("list_wakes", json!({})),
        ];
        let mut owned_clones = 0usize;
        for _ in 0..10 {
            for (name, args) in &unchanged {
                let got = resolve_handles_cow(&handles, name, args);
                if matches!(got, Cow::Owned(_)) { owned_clones += 1; }
                assert_eq!(got.as_ref(), args);
            }
        }
        assert_eq!(owned_clones, 0, "100 unchanged calls: 0 clones vs 100 old clones");
        assert_eq!(handles.0.load(Ordering::Relaxed), 0, "non-handle strings never query archive");

        let input_fixture = json!({"chunk_id": "h7"});
        let rewrote = resolve_handles_cow(&handles, "screen_frames", &input_fixture);
        assert!(matches!(rewrote, Cow::Owned(_)));
        assert_eq!(rewrote["chunk_id"], "99:text:utterance:s1:7");
        assert_eq!(handles.0.load(Ordering::Relaxed), 1, "handle resolved once, not twice");

        // 3. Scoped permissions + dynamic `Allow::Where` exposure preservation (zero real side effects).
        DYNAMIC_ALLOW_FORGET.store(false, Ordering::Release);
        let host = Arc::new(StubHost { actions: Default::default() });
        let own = Arc::new(StubScope { recorded: Default::default() });
        let gate = Arc::new(DeliveryGate::new(true));
        let lifetime = Arc::new(DeliveryGate::new(true));
        let service = Service {
            host: host.clone(),
            archive: Arc::new(UnavailableArchive),
            bearer: "Bearer test-token".into(),
            authority: "127.0.0.1:0".into(),
            generation: "gen1".into(),
            gate: gate.clone(),
            lifetime: lifetime.clone(),
            scope: Some(Scope { token: "test-token".into(), allow: Allow::Where(dynamic_policy), own: own.clone() }),
            more: Default::default(),
        };
        let permit = gate.permit().unwrap().scoped(lifetime.permit().unwrap());

        // Own tool runs first.
        let own_res = scoped_answer(&service, &json!({"name": "own_ping", "arguments": {}}), &json!(1), &permit).await.unwrap();
        assert_eq!(own_res["content"][0]["text"], "pong");

        // Allowed host tool (`list_wakes`) succeeds via stub host.
        let ok_res = scoped_answer(&service, &json!({"name": "list_wakes", "arguments": {}}), &json!(2), &permit).await.unwrap();
        assert_eq!(ok_res["content"][0]["text"], "stub:list_wakes");

        // Rare tool denied while dynamic flag is false.
        let denied = scoped_answer(
            &service,
            &json!({"name": "forget_range", "arguments": {"start": "2026-12-15T10:00:00+01:00", "end": "2026-12-15T10:05:00+01:00", "dry_run": true}}),
            &json!(3),
            &permit,
        ).await.unwrap_err();
        assert_eq!(denied.0, -32602);
        assert!(denied.1.contains("not available to this agent"));

        // Dynamic flag flips to true: immediately allowed with no stale caching of permissions.
        DYNAMIC_ALLOW_FORGET.store(true, Ordering::Release);
        let allowed = scoped_answer(
            &service,
            &json!({"name": "forget_range", "arguments": {"start": "2026-12-15T10:00:00+01:00", "end": "2026-12-15T10:05:00+01:00", "dry_run": true}}),
            &json!(4),
            &permit,
        ).await.unwrap();
        assert_eq!(allowed["content"][0]["text"], "stub:forget_range");

        // Unknown tool still returns helpful `isError` suggestions.
        let unk = scoped_answer(&service, &json!({"name": "speek", "arguments": {}}), &json!(5), &permit).await.unwrap();
        assert_eq!(unk["isError"], true);
        assert!(unk["content"][0]["text"].as_str().unwrap().contains("speak"));
        assert_eq!(host.actions.lock().unwrap().len(), 2);
        assert_eq!(own.recorded.lock().unwrap().len(), 3);
    }
}
