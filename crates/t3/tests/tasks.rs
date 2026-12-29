//! Night 20 Oct (bug notes 18-17-04, 18-24-56, 18-29-07, 18-29-34, 18-32-31; day review T1–T3): Heimdall's T3 tools
//! under T3's own names, one call per action, compact answers, and no false wakes. Against a local fake T3 whose
//! threads have runs and timelines like the real one (positions, activity vs messages, UTF-16 text pages, sub-agent
//! items, background commands and their notifications). Never touches the real T3 Code.
use agent::{
    actions::{ActionSink, Actions, Notice, Question},
    delivery::{DeliveryGate, DeliveryPermit},
};
use anyhow::Result;
use axum::{extract::State, http::HeaderMap, response::IntoResponse, response::Response, routing::{get, post}, Json, Router};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3::client::Credential;
use t3::{Client, CredentialStore, Workers};

#[derive(Default)]
struct Store(Mutex<Option<Credential>>);
impl CredentialStore for Store {
    fn load(&self) -> Result<Option<Credential>> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn save(&self, c: &Credential) -> Result<()> {
        *self.0.lock().unwrap() = Some(c.clone());
        Ok(())
    }
}
#[derive(Default)]
struct Sink {
    deliveries: Mutex<Vec<(String, String)>>,
    /// The next delivery is taken by the agent but its acknowledgement is lost (Heimdall quits in between).
    lose_ack: std::sync::atomic::AtomicBool,
    /// The next restart notice's delivery times out before the agent takes it (Pi still starting).
    fail_restart: std::sync::atomic::AtomicBool,
    /// A notice the agent cannot take (every attempt fails, nothing delivered).
    refuse: Mutex<Option<String>>,
    /// Runs with each delivery the agent took, while it is still being delivered (a reply that comes back at once).
    #[allow(clippy::type_complexity)]
    on_deliver: Mutex<Option<Box<dyn Fn(&str) + Send + Sync>>>,
}
impl ActionSink for Sink {
    fn notice(&self, _: &Notice, p: &DeliveryPermit) -> Result<()> {
        p.check()
    }
    fn question(&self, _: &Question, p: &DeliveryPermit) -> Result<()> {
        p.check()
    }
    fn question_closed(&self, _: &str, _: &str, p: &DeliveryPermit) -> Result<()> {
        p.check()
    }
    fn deliver(&self, id: &str, text: &str, p: &DeliveryPermit) -> Result<()> {
        p.check()?;
        if id.starts_with("t3-restarted:") && self.fail_restart.swap(false, std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("timed out waiting for the agent to take the notice");
        }
        if self.refuse.lock().unwrap().as_deref() == Some(id) {
            anyhow::bail!("the agent cannot take {id}");
        }
        self.deliveries.lock().unwrap().push((id.into(), text.into()));
        if let Some(hook) = self.on_deliver.lock().unwrap().as_ref() {
            hook(id);
        }
        if self.lose_ack.swap(false, std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("Heimdall quit before the delivery was acknowledged");
        }
        Ok(())
    }
    fn reload(&self, _: &str, p: &DeliveryPermit) -> Result<()> {
        p.check()
    }
}

const ACTIVE: [&str; 5] = ["preparing", "queued", "starting", "running", "waiting"];
/// Whether T3 was asked to archive `thread`: how a close shows (the line a closed task's notice carried until 22 Nov
/// is never said now, so no test can read it there; review 22 Nov N13).
fn closed(l: &Lab, thread: &str) -> bool {
    l.calls("t3_thread_organize").contains(&json!({"threadId":thread,"action":"archive"}))
}
/// Now plus `offset_s`. The fake's "now" never repeats: two items written in the same microsecond would tie, and
/// the order of times is what the scan reads (a test flaked on such a tie).
fn iso(offset_s: i64) -> String {
    static LAST: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let now = chrono::Utc::now().timestamp_micros();
    let prev = LAST.fetch_max(now, std::sync::atomic::Ordering::SeqCst);
    let now = if now <= prev { LAST.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 } else { now };
    (chrono::DateTime::from_timestamp_micros(now).unwrap() + chrono::Duration::seconds(offset_s)).to_rfc3339()
}
#[derive(Default)]
struct Fake {
    without_queue: std::sync::atomic::AtomicBool,
    lose_launch_reply: std::sync::atomic::AtomicBool,
    omit_launch_run: std::sync::atomic::AtomicBool,
    threads: Mutex<Vec<Value>>,
    calls: Mutex<Vec<(String, Value)>>,
    root: Mutex<String>,
    changed: tokio::sync::Notify,
    /// A T3 build that marks t3_thread_send idempotent and not destructive (the 19 Oct build marks it destructive).
    idempotent_send: std::sync::atomic::AtomicBool,
    /// T3's pending-request listing fails (as the renamed tool did from 1 Nov until 0.1.6's name was used).
    fail_requests: std::sync::atomic::AtomicBool,
    /// T3 lists Toby's second Claude account (`claudeAgent_claude_code_2`) beside the main one.
    second_account: std::sync::atomic::AtomicBool,
    /// night1202 persona-crew: T3 lists Antigravity, another harness that offers Claude Opus too (and gpt-6-luna).
    antigravity: std::sync::atomic::AtomicBool,
    /// Every send and thread read fails as if T3 were busy or restarting (crewmates: the inbox keeps the message).
    fail_sends: std::sync::atomic::AtomicBool,
    /// Reads without `afterPosition` answer the newest page, newest first, as real T3 does (its tool's own words;
    /// review r3, neon B3). Off by default: the older tests were written against reads from the first item.
    newest_first: std::sync::atomic::AtomicBool,
}
fn catalog(s: &Fake) -> Value {
    let open = json!({"type":"object","additionalProperties":true});
    let tool = |name: &str, ro: bool, destructive: bool| json!({"name":name,"description":format!("{name}."),"inputSchema":open,"annotations":{"readOnlyHint":ro,"idempotentHint":ro,"destructiveHint":destructive}});
    let mut send = tool("t3_thread_send",false,true);
    if s.idempotent_send.load(std::sync::atomic::Ordering::Relaxed) {
        send["annotations"] = json!({"readOnlyHint":false,"idempotentHint":true,"destructiveHint":false});
    }
    let mut catalog = json!({"tools":[
        tool("orchestrator_capabilities",true,false), tool("t3_project_list",true,false), tool("t3_thread_list",true,false),
        tool("t3_thread_read",false,false), tool("t3_thread_wait",true,false), tool("t3_thread_launch",false,true),
        send, tool("t3_thread_interrupt",false,true), tool("t3_thread_organize",false,true),
        // T3 0.1.6's action tools (bug note 2026-11-02T14-56-51-3): one tool, an `action`.
        tool("t3_pending_request",false,true), tool("t3_queue",false,true), tool("t3_thread_configure",false,true),
    ]});
    if s.without_queue.load(std::sync::atomic::Ordering::Relaxed) {
        catalog["tools"].as_array_mut().unwrap().retain(|t| t["name"] != "t3_queue");
    }
    catalog
}
/// Opus as the installed T3 lists it since its 23 Oct update (`values` and `default`; bug note 2026-10-23T01-29-13).
fn live_options() -> Value {
    json!([{"id":"effort","values":["low","medium","high","xhigh","max","ultracode","ultrathink"],"default":"medium"},
        {"id":"fastMode","values":[false,true]}])
}
fn capabilities(s: &Fake) -> Value {
    let mut c = capabilities_one();
    if s.second_account.load(std::sync::atomic::Ordering::Acquire) {
        let mut two = c["providers"][0].clone();
        two["providerInstanceId"] = json!("claudeAgent_claude_code_2");
        c["providers"].as_array_mut().unwrap().insert(1, two);
    }
    if s.antigravity.load(std::sync::atomic::Ordering::Acquire) {
        let effort = json!([{"id":"effort","type":"select","options":[{"id":"medium","isDefault":true},{"id":"high"}]}]);
        let thought = json!([{"id":"thought_level","type":"select","options":[{"id":"low"},{"id":"medium"},{"id":"high","isDefault":true},{"id":"xhigh"}]}]);
        c["providers"].as_array_mut().unwrap().push(json!({"providerInstanceId":"antigravity","driverKind":"antigravity","runtimeModes":null,"constraints":[],
            "models":[{"id":"claude-opus-5-5","options":live_options()},{"id":"gpt-6-luna","options":effort},{"id":"gemini-4-neon","options":thought}]}));
    }
    c
}
fn capabilities_one() -> Value {
    let effort = |default: &str| {
        let choices: Vec<Value> = ["low", "medium", "high", "max"].iter().map(|o| json!({"id":o,"isDefault":*o == default})).collect();
        json!([{"id":"effort","type":"select","options":choices}])
    };
    json!({"runtimeMode":"full-access","providers":[
        {"providerInstanceId":"claudeAgent","driverKind":"claudeAgent","runtimeModes":null,"constraints":[],"models":[
            {"id":"claude-haiku-5-5","options":effort("medium")},{"id":"claude-opus-5-5","options":live_options()}]},
        {"providerInstanceId":"codex","driverKind":"codex","runtimeModes":null,"constraints":[],"models":[{"id":"gpt-6-luna","options":[]}]},
        {"providerInstanceId":"cursor","driverKind":"cursor","constraints":["Provider instance is disabled."],"models":[{"id":"claude-opus-5-5"}]}]})
}
/// The installed T3's thread shell (threadShellFromProjection): the status is the latest run's (a queued run held in
/// the queue does not count), the active run the latest preparing, starting or running one.
fn detail(t: &Value) -> Value {
    let runs = t["runs"].as_array().unwrap();
    let latest = runs.iter().rev().find(|r| !(r["status"] == "queued" && r["queueHeld"] == true));
    let active = runs.iter().rev().find(|r| ["preparing", "starting", "running"].contains(&r["status"].as_str().unwrap()));
    let status = latest.map(|r| r["status"].clone()).unwrap_or(json!("idle"));
    let latest_id = latest.map(|r| r["runId"].clone());
    let active_id = active.map(|r| r["runId"].clone());
    // `approvals`: approval waits T3 counts without listing a request id (the count beyond `pending`).
    let pending = t["pending"].as_array().unwrap().len() + t["approvals"].as_u64().unwrap_or(0) as usize;
    let count = t["items"].as_array().unwrap().len();
    // `holds`: work of its own that T3 says holds the finished thread ("waiting", `pendingBackgroundTasks`).
    let holds = t["holds"].as_array().filter(|h| !h.is_empty() && active.is_none()).cloned();
    let status = if holds.is_some() { json!("waiting") } else { status };
    let mut shell = json!({"threadId":t["threadId"],"projectId":t["projectId"],"title":t["title"],"model":t["model"],"providerInstanceId":t["provider"].as_str().unwrap_or("claudeAgent"),
        "status":status,"latestRunId":latest_id,"activeRunId":active_id,"pendingRequestCount":pending,"itemCount":count,
        "archived":t["archived"],"runtimeMode":"full-access","relationshipToParent":t["relationshipToParent"],"parentThreadId":t["parentThreadId"],"creationSource":t["creationSource"],"updatedAt":t["updatedAt"],"createdAt":t["updatedAt"],"link":t["link"]});
    if let Some(h) = holds { shell["pendingBackgroundTasks"] = json!(h); }
    // night1126 crew-switchover: a T3 that reports its background work says so also when there is none.
    else if t["listsBackground"] == true { shell["pendingBackgroundTasks"] = json!([]); }
    shell
}
/// A `t3_thread_list` row as the installed T3 lists it (live key list, 6 Nov; bug note 2026-11-06T11-57-54): no
/// `activeRunId` and no `pendingRequestCount`, which only the read shell (`detail`) carries.
fn row(t: &Value) -> Value {
    let mut d = detail(t);
    d.as_object_mut().unwrap().remove("activeRunId");
    d.as_object_mut().unwrap().remove("pendingRequestCount");
    d
}
async fn mcp(State(s): State<Arc<Fake>>, _h: HeaderMap, Json(v): Json<Value>) -> Response {
    let id = v["id"].clone();
    match v["method"].as_str().unwrap_or("") {
        "initialize" => return ([("Mcp-Session-Id", "s1")], Json(json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"Fake T3","version":"1"}}}))).into_response(),
        "notifications/initialized" => return axum::http::StatusCode::ACCEPTED.into_response(),
        "tools/list" => return Json(json!({"jsonrpc":"2.0","id":id,"result":catalog(&s)})).into_response(),
        _ => {}
    }
    let name = v["params"]["name"].as_str().unwrap().to_owned();
    let a = v["params"]["arguments"].clone();
    s.calls.lock().unwrap().push((name.clone(), a.clone()));
    if s.fail_sends.load(std::sync::atomic::Ordering::Acquire) && matches!(name.as_str(), "t3_thread_send" | "t3_thread_read" | "t3_thread_launch") {
        return Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"T3 is restarting"}})).into_response();
    }
    let fail = |text: &str| Json(json!({"jsonrpc":"2.0","id":id,"result":{"isError":true,"content":[{"type":"text","text":text}]}})).into_response();
    let result = match name.as_str() {
        "orchestrator_capabilities" => capabilities(&s),
        "t3_project_list" => json!({"projects":[{"id":"p-vault","title":"Vault","workspaceRoot":*s.root.lock().unwrap()},{"id":"p-scratch","title":"No project","workspaceRoot":"/nonexistent-scratch"}],"nextCursor":null}),
        "t3_thread_list" => {
            let statuses: Vec<Value> = a["statuses"].as_array().cloned().unwrap_or_default();
            let mut rows: Vec<Value> = s.threads.lock().unwrap().iter()
                .filter(|t| a["allProjects"] == true || t["projectId"] == a["projectId"])
                .filter(|t| a["includeSubagents"] == true || t["relationshipToParent"] != "subagent")
                .filter(|t| a["titleContains"].as_str().is_none_or(|q| t["title"].as_str().unwrap().contains(q)))
                .map(row)
                .filter(|r| statuses.is_empty() || statuses.contains(&r["status"]))
                .collect();
            rows.sort_by(|x, y| y["updatedAt"].as_str().cmp(&x["updatedAt"].as_str()));
            let total = rows.len();
            let offset = a["cursor"].as_u64().unwrap_or(0) as usize;
            let limit = a["limit"].as_u64().unwrap_or(50) as usize;
            let page: Vec<Value> = rows.into_iter().skip(offset).take(limit).collect();
            let next = if offset + page.len() < total { json!(offset + page.len()) } else { Value::Null };
            json!({"projectId":a["projectId"],"threads":page,"nextCursor":next,"total":total})
        }
        "t3_thread_read" => {
            let threads = s.threads.lock().unwrap();
            let Some(t) = threads.iter().find(|t| t["threadId"] == a["threadId"]) else { return fail("Thread not found") };
            let messages = a["view"].as_str().unwrap_or("messages") == "messages";
            let all: Vec<&Value> = t["items"].as_array().unwrap().iter()
                .filter(|i| !messages || a["itemId"].is_string() || ["user_message","assistant_message","proposed_plan"].contains(&i["type"].as_str().unwrap()))
                .collect();
            let limit = a["limit"].as_u64().unwrap_or(20) as usize;
            let chosen: Vec<&Value> = if let Some(item) = a["itemId"].as_str() {
                all.into_iter().filter(|i| i["itemId"] == item).collect()
            } else if a["afterPosition"].is_null() && s.newest_first.load(std::sync::atomic::Ordering::Acquire) {
                // Real T3 (its tool's own words): without a position it answers the newest page, newest first
                // (`afterPosition: -1` reads from the start; review r3, neon B3).
                let n = all.len();
                let mut newest: Vec<&Value> = all.into_iter().skip(n.saturating_sub(limit)).collect();
                newest.reverse();
                newest
            } else {
                all.into_iter().filter(|i| a["afterPosition"].as_i64().is_none_or(|p| i["position"].as_i64().unwrap() > p)).collect()
            };
            let more = chosen.len() > limit;
            let max = a["maxCharsPerItem"].as_u64().unwrap_or(4000) as usize;
            let offset = a["textOffset"].as_u64().unwrap_or(0) as usize;
            let items: Vec<Value> = chosen.into_iter().take(limit).map(|i| {
                let units: Vec<u16> = i["text"].as_str().unwrap_or("").encode_utf16().collect();
                let start = offset.min(units.len());
                let mut end = (start + max).min(units.len());
                if end < units.len() && (0xDC00..0xE000).contains(&units[end]) { end -= 1; }
                let mut out = i.clone();
                out["text"] = json!(String::from_utf16(&units[start..end]).unwrap());
                out["textTruncated"] = json!(end < units.len());
                out["nextTextOffset"] = if end < units.len() { json!(end) } else { Value::Null };
                out
            }).collect();
            // Each run names the account it ran on (installed T3's `OrchestratorMcpThreadRun.providerInstanceId`): its own
            // when a move stamped it (`t3_thread_configure`), else the thread's.
            let runs: Vec<Value> = t["runs"].as_array().unwrap().iter().rev().take(a["runLimit"].as_u64().unwrap_or(10) as usize).cloned()
                .map(|mut r| { if r["providerInstanceId"].is_null() { r["providerInstanceId"] = json!(t["provider"].as_str().unwrap_or("claudeAgent")); } r }).collect();
            json!({"thread":detail(t),"recentRuns":runs,"items":items,"nextPosition":items.last().map(|i| i["position"].clone()).unwrap_or(a["afterPosition"].clone()),"hasMore":more})
        }
        "t3_thread_launch" => {
            let mut threads = s.threads.lock().unwrap();
            let n = threads.len();
            let tid = format!("mcp:task-{n}");
            let run = format!("run:{tid}:1");
            threads.push(json!({"threadId":tid,"projectId":a["projectId"],"title":a["title"],"model":a["modelSelection"]["model"],"provider":a["modelSelection"]["instanceId"],"archived":false,"pending":[],"relationshipToParent":null,"updatedAt":iso(0),
                "runs":[{"runId":run,"ordinal":1,"status":"running","model":a["modelSelection"]["model"],"requestedAt":iso(0),"startedAt":iso(0),"completedAt":null}],
                "items":[{"position":0,"itemId":format!("{tid}:brief"),"runId":run,"type":"user_message","status":"completed","text":a["message"],"createdBy":"agent","creationSource":"mcp","visibility":"local","updatedAt":iso(0)}]}));
            if s.lose_launch_reply.load(std::sync::atomic::Ordering::Acquire) {
                return fail("launch response lost after thread creation");
            }
            let mut reply = json!({"threadId":tid,"projectId":a["projectId"],"runId":run,"status":"running","modelSelection":a["modelSelection"]});
            if s.omit_launch_run.load(std::sync::atomic::Ordering::Acquire) {
                reply.as_object_mut().unwrap().remove("runId");
            }
            reply
        }
        "t3_thread_send" => {
            let mut threads = s.threads.lock().unwrap();
            let Some(t) = threads.iter_mut().find(|t| t["threadId"] == a["threadId"]) else { return fail("Thread not found") };
            // T3 0.1.x refuses a message into an archived thread (log sweep 8 Nov, finding 1).
            if t["archived"] == true {
                return fail(&format!(r#"{{"_tag":"OrchestratorMcpFailure","code":"thread_not_sendable","message":"Thread {} is archived and cannot receive messages."}}"#, t["threadId"].as_str().unwrap()));
            }
            let active = t["runs"].as_array().unwrap().iter().rev().find(|r| ACTIVE.contains(&r["status"].as_str().unwrap())).map(|r| r["runId"].clone());
            // T3 0.1.x refuses a steer when no turn runs (bug note 2026-11-10T09-03-14; Heimdall's log, 5 Nov 07:44).
            if a["mode"] == "steer" && active.is_none() {
                return fail(&format!(r#"{{"_tag":"OrchestratorMcpFailure","code":"thread_not_sendable","message":"Thread {} has no running turn that can be steered."}}"#, t["threadId"].as_str().unwrap()));
            }
            let (run, delivery) = match active {
                // T3's queue_after_active: a run of its own that starts when the current turn ends.
                Some(_) if a["mode"] == "queue" => {
                    let n = t["runs"].as_array().unwrap().len() + 1;
                    let r = json!(format!("run:{}:{n}", t["threadId"].as_str().unwrap()));
                    let model = t["model"].clone();
                    t["runs"].as_array_mut().unwrap().push(json!({"runId":r,"ordinal":n,"status":"queued","model":model,"requestedAt":iso(0),"startedAt":null,"completedAt":null}));
                    (r, "queued")
                }
                Some(r) => (r, "steered"),
                // Bug note 2026-12-12T19-53-52: T3 fails a new turn at once when its settings changed while the session
                // still runs background work (`refusesTurns`): the message, then its error item.
                // `refusesHidden`: it refuses for work its listing does not show (review of fa3ed5fb3).
                None if t["refusesTurns"] == true && (t["holds"].as_array().is_some_and(|h| !h.is_empty()) || t["refusesHidden"] == true) => {
                    let n = t["runs"].as_array().unwrap().len() + 1;
                    let r = json!(format!("run:{}:{n}", t["threadId"].as_str().unwrap()));
                    let model = t["model"].clone();
                    t["runs"].as_array_mut().unwrap().push(json!({"runId":r,"ordinal":n,"status":"failed","model":model,"requestedAt":iso(0),"startedAt":iso(0),"completedAt":iso(0)}));
                    let pos = t["items"].as_array().unwrap().len();
                    t["items"].as_array_mut().unwrap().push(json!({"position":pos,"itemId":format!("sent-{pos}"),"runId":r,"type":"user_message","status":"completed","text":a["message"],"createdBy":"agent","creationSource":"mcp","visibility":"local","updatedAt":iso(0)}));
                    t["items"].as_array_mut().unwrap().push(json!({"position":pos + 1,"itemId":format!("failure-{pos}"),"runId":r,"type":"error","status":"failed","title":"Provider error","text":"Claude is still running background agents or commands, and this model or setting change would end them. Wait for them to finish, or press Stop, then send the message again.","visibility":"local","updatedAt":iso(0)}));
                    return Json(json!({"jsonrpc":"2.0","id":id,"result":{"structuredContent":{"threadId":a["threadId"],"messageId":"m","runId":r,"status":"running","delivery":"started"},"content":[{"type":"text","text":json!({"threadId":a["threadId"],"runId":r,"status":"running","delivery":"started"}).to_string()}]}})).into_response();
                }
                None => {
                    let n = t["runs"].as_array().unwrap().len() + 1;
                    let r = json!(format!("run:{}:{n}", t["threadId"].as_str().unwrap()));
                    let model = t["model"].clone();
                    t["runs"].as_array_mut().unwrap().push(json!({"runId":r,"ordinal":n,"status":"running","model":model,"requestedAt":iso(0),"startedAt":iso(0),"completedAt":null}));
                    (r, "started")
                }
            };
            let pos = t["items"].as_array().unwrap().len();
            t["items"].as_array_mut().unwrap().push(json!({"position":pos,"itemId":format!("sent-{pos}"),"runId":run,"type":"user_message","status":"completed","text":a["message"],"createdBy":"agent","creationSource":"mcp","visibility":"local","updatedAt":iso(0)}));
            t["updatedAt"] = json!(iso(0));
            json!({"threadId":a["threadId"],"messageId":"m","runId":run,"status":if delivery == "queued" { "queued" } else { "running" },"delivery":delivery})
        }
        // The queue: a queued run's message is its user_message item.
        "t3_queue" if a["action"] == "list" => {
            let threads = s.threads.lock().unwrap();
            let t = threads.iter().find(|t| t["threadId"] == a["threadId"]).unwrap();
            let items: Vec<Value> = t["runs"].as_array().unwrap().iter().filter(|r| r["status"] == "queued").map(|r| {
                let text = t["items"].as_array().unwrap().iter().find(|i| i["runId"] == r["runId"] && i["type"] == "user_message").map(|i| i["text"].clone()).unwrap_or(json!(""));
                json!({"queuedRunId":r["runId"],"text":text,"truncated":false})
            }).collect();
            json!({"items":items,"nextCursor":null})
        }
        "t3_queue" if a["action"] == "edit" => {
            let mut threads = s.threads.lock().unwrap();
            let t = threads.iter_mut().find(|t| t["threadId"] == a["threadId"]).unwrap();
            if !t["runs"].as_array().unwrap().iter().any(|r| r["runId"] == a["queuedRunId"] && r["status"] == "queued") { return fail("Run is no longer queued") }
            for i in t["items"].as_array_mut().unwrap().iter_mut().filter(|i| i["runId"] == a["queuedRunId"] && i["type"] == "user_message") {
                i["text"] = a["text"].clone();
            }
            json!({"sequence":1})
        }
        // night1126 crew-switchover: taking back a queued message, or sending it into the running turn now.
        "t3_queue" if a["action"] == "cancel" || a["action"] == "promote_to_steer" => {
            let mut threads = s.threads.lock().unwrap();
            let t = threads.iter_mut().find(|t| t["threadId"] == a["threadId"]).unwrap();
            let Some(i) = t["runs"].as_array().unwrap().iter().position(|r| r["runId"] == a["queuedRunId"] && r["status"] == "queued") else { return fail("Run is no longer queued") };
            if a["action"] == "cancel" {
                t["runs"][i]["status"] = json!("cancelled");
                t["runs"][i]["completedAt"] = json!(iso(0));
            } else {
                let target = a["targetRunId"].clone();
                t["runs"].as_array_mut().unwrap().remove(i);
                for item in t["items"].as_array_mut().unwrap().iter_mut().filter(|x| x["runId"] == a["queuedRunId"]) {
                    item["runId"] = target.clone();
                }
            }
            json!({"sequence":1})
        }
        // The account and model a thread runs on next (bug note 2026-11-06T12-26-36: the relay's move at 12:26).
        "t3_thread_configure" => {
            let mut threads = s.threads.lock().unwrap();
            // night1126 crew-switchover: T3 refuses a move while the session holds children that stopped (24 Nov 08:07):
            // a child marked `holdsSession` and not archived.
            if threads.iter().any(|c| c["parentThreadId"] == a["threadId"] && c["holdsSession"] == true && c["archived"] != true) {
                return fail(r#"{"_tag":"OrchestratorMcpFailure","code":"orchestration_error","message":"The current session is still running background agents or commands, and this change would end them. Wait for them to finish, or press Stop, then try again."}"#);
            }
            let Some(t) = threads.iter_mut().find(|t| t["threadId"] == a["threadId"]) else { return fail("Thread not found") };
            // The runs so far ran on the account it leaves.
            let before = json!(t["provider"].as_str().unwrap_or("claudeAgent"));
            for r in t["runs"].as_array_mut().unwrap().iter_mut().filter(|r| r["providerInstanceId"].is_null()) {
                r["providerInstanceId"] = before.clone();
            }
            t["provider"] = a["modelSelection"]["instanceId"].clone();
            t["model"] = a["modelSelection"]["model"].clone();
            json!({"sequence":1})
        }
        "t3_thread_interrupt" => {
            let mut threads = s.threads.lock().unwrap();
            let t = threads.iter_mut().find(|t| t["threadId"] == a["threadId"]).unwrap();
            for r in t["runs"].as_array_mut().unwrap().iter_mut().filter(|r| ACTIVE.contains(&r["status"].as_str().unwrap())) {
                r["status"] = json!("interrupted");
                r["completedAt"] = json!(iso(0));
            }
            s.changed.notify_waiters();
            json!({"threadId":a["threadId"],"runId":null,"status":"interrupt_requested"})
        }
        "t3_thread_organize" => {
            let mut threads = s.threads.lock().unwrap();
            if a["action"] == "archive" || a["action"] == "unarchive" {
                let t = threads.iter_mut().find(|t| t["threadId"] == a["threadId"]).unwrap();
                // T3 refuses to unarchive a thread that is not archived (3 and 4 Nov).
                if a["action"] == "unarchive" && t["archived"] != true {
                    return fail(&format!(r#"{{"_tag":"OrchestratorMcpFailure","code":"orchestration_error","message":"Thread {} is not archived."}}"#, t["threadId"].as_str().unwrap()));
                }
                // And to archive one that is (review 1111 S5).
                if a["action"] == "archive" && t["archived"] == true {
                    return fail(&format!(r#"{{"_tag":"OrchestratorMcpFailure","code":"orchestration_error","message":"Thread {} is already archived."}}"#, t["threadId"].as_str().unwrap()));
                }
                t["archived"] = json!(a["action"] == "archive");
            }
            json!({"sequence":1})
        }
        "t3_thread_wait" => {
            let deadline = tokio::time::Instant::now() + Duration::from_millis(a["timeoutMs"].as_u64().unwrap_or(1000).min(3000));
            loop {
                let notified = s.changed.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                let status = {
                    let threads = s.threads.lock().unwrap();
                    let t = threads.iter().find(|t| t["threadId"] == a["threadId"]).unwrap();
                    t["runs"].as_array().unwrap().iter().find(|r| a["runId"].is_null() || r["runId"] == a["runId"]).map(|r| r["status"].clone()).unwrap_or(json!("idle"))
                };
                if !ACTIVE.contains(&status.as_str().unwrap()) {
                    break json!({"threadId":a["threadId"],"runId":a["runId"],"status":status,"timedOut":false});
                }
                if tokio::time::timeout_at(deadline, notified).await.is_err() {
                    break json!({"threadId":a["threadId"],"runId":a["runId"],"status":status,"timedOut":true});
                }
            }
        }
        "t3_pending_request" if a["action"] == "list" => {
            if s.fail_requests.load(std::sync::atomic::Ordering::Acquire) { return fail("T3_CAPABILITY_MISSING") }
            json!({"requestIds":s.threads.lock().unwrap().iter().find(|t| t["threadId"] == a["threadId"]).unwrap()["pending"]})
        }
        // The relay's direct job (req-3) asks its own question, so a nested sub-agent's text can never pass for it.
        "t3_pending_request" if a["action"] == "read" => {
            let question = if a["requestId"] == "req-3" { "Which relay step first?" } else { "Which engine first?" };
            json!({"requestId":a["requestId"],"questions":[{"id":"q","question":question,"options":[]}]})
        }
        other => panic!("unexpected T3 call {other}"),
    };
    Json(json!({"jsonrpc":"2.0","id":id,"result":{"structuredContent":result,"content":[{"type":"text","text":result.to_string()}]}})).into_response()
}

struct Lab {
    dir: tempfile::TempDir,
    s: Arc<Fake>,
    server: tokio::task::JoinHandle<()>,
    sink: Arc<Sink>,
    w: Arc<Workers>,
    gate: Arc<DeliveryGate>,
}
impl Drop for Lab {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Lab {
    async fn new() -> Self {
        // night1130 accounts-routing: each test's account rules (allowed list, accounts seen dead) are its own.
        agent::accounts::isolate_this_thread();
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let s = Arc::new(Fake::default());
        *s.root.lock().unwrap() = std::fs::canonicalize(dir.path()).unwrap().to_string_lossy().into_owned();
        let app = Router::new()
            .route("/mcp", post(mcp))
            .route("/.well-known/t3/environment", get(|| async { Json(json!({"environmentId":"env"})) }))
            .with_state(s.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let runtime = dir.path().join("runtime.json");
        std::fs::write(&runtime, json!({"port":origin.rsplit(':').next().unwrap().parse::<u16>().unwrap()}).to_string()).unwrap();
        let store = Arc::new(Store::default());
        store.save(&Credential { token: "t".into(), expires_ms: agent::now_ms() + 30 * 24 * 60 * 60 * 1000, environment: "env".into(), revoked: false }).unwrap();
        let client = Arc::new(Client::new(runtime, store).unwrap());
        let actions = Arc::new(Actions::open(&dir.path().join("actions.db")).unwrap());
        let sink = Arc::new(Sink::default());
        actions.attach(sink.clone());
        let w = Arc::new(Workers::open(&dir.path().join("workers.db"), client, actions).unwrap());
        // No waiting in tests: children closed or background left running are judged on the next pass.
        w.set_hold_timing(0, 60 * 60 * 1000);
        // Fake T3 tests have no real OS provider processes; default probe to Unknown so quiet time alone never overrides.
        w.set_command_probe(Arc::new(|_, _| t3::watchers::CommandProbe::Unknown));
        Self { dir, s, server, sink, w, gate: Arc::new(DeliveryGate::new(true)) }
    }
    fn p(&self) -> DeliveryPermit {
        self.gate.permit().unwrap()
    }
    async fn call(&self, tool: &str, args: Value) -> Result<String> {
        self.w.execute(tool, args, &uuid::Uuid::new_v4().to_string(), &self.p()).await
    }
    async fn pass(&self) {
        self.w.scan_all(&self.p()).await.unwrap();
    }
    fn calls(&self, name: &str) -> Vec<Value> {
        self.s.calls.lock().unwrap().iter().filter(|(n, _)| n == name).map(|(_, a)| a.clone()).collect()
    }
    fn deliveries(&self) -> Vec<(String, String)> {
        self.sink.deliveries.lock().unwrap().clone()
    }
    fn with<R>(&self, thread: &str, f: impl FnOnce(&mut Value) -> R) -> R {
        let mut threads = self.s.threads.lock().unwrap();
        let r = f(threads.iter_mut().find(|t| t["threadId"] == thread).unwrap());
        self.s.changed.notify_waiters();
        r
    }
    /// Append a timeline item to the thread's latest run; returns its id.
    fn item(&self, thread: &str, kind: &str, status: &str, text: &str, extra: Value) -> String {
        let run = self.with(thread, |t| t["runs"].as_array().unwrap().last().unwrap()["runId"].as_str().unwrap().to_owned());
        self.item_in(thread, &run, kind, status, text, extra)
    }
    /// Append a timeline item to one run of the thread; returns its id.
    fn item_in(&self, thread: &str, run: &str, kind: &str, status: &str, text: &str, extra: Value) -> String {
        self.with(thread, |t| {
            let pos = t["items"].as_array().unwrap().len();
            let run = json!(run);
            let id = format!("{}:item-{pos}", t["threadId"].as_str().unwrap());
            let mut i = json!({"position":pos,"itemId":id,"runId":run,"type":kind,"status":status,"text":text,"visibility":"local","createdBy":null,"updatedAt":iso(0)});
            for (k, v) in extra.as_object().into_iter().flatten() {
                i[k] = v.clone();
            }
            t["items"].as_array_mut().unwrap().push(i);
            t["updatedAt"] = json!(iso(0));
            id
        })
    }
    /// An item changes in place (a sub-agent closing): its status and its update time.
    fn set_item(&self, thread: &str, item: &str, status: &str) {
        self.with(thread, |t| {
            for i in t["items"].as_array_mut().unwrap().iter_mut().filter(|i| i["itemId"] == item) {
                i["status"] = json!(status);
                i["updatedAt"] = json!(iso(0));
            }
        })
    }
    /// A SendMessage to a finished Claude sub-agent resumes it: the same item, at its old position, moves to the
    /// thread's latest run and runs again (installed T3, 20 Oct 19:20, "Resuming agent a3eb6be").
    fn reopen(&self, thread: &str, item: &str) {
        self.with(thread, |t| {
            let run = t["runs"].as_array().unwrap().last().unwrap()["runId"].clone();
            for i in t["items"].as_array_mut().unwrap().iter_mut().filter(|i| i["itemId"] == item) {
                i["status"] = json!("running");
                i["runId"] = run.clone();
                i["updatedAt"] = json!(iso(0));
            }
        })
    }
    /// The turn T3 queues to hand finished sub-agents to the parent when they finished during its running turn:
    /// requested before that turn ends, no item until it starts (installed T3, 20 Oct: requested 19:18:59.539, the
    /// turn before completed .541, its first item, a notification, .573, started .602). Returns its run id.
    fn queue_run(&self, thread: &str) -> String {
        self.with(thread, |t| {
            let n = t["runs"].as_array().unwrap().len() + 1;
            let run = format!("run:{}:{n}", t["threadId"].as_str().unwrap());
            let model = t["model"].clone();
            t["runs"].as_array_mut().unwrap().push(json!({"runId":run,"ordinal":n,"status":"queued","model":model,"requestedAt":iso(0),"startedAt":null,"completedAt":null}));
            run
        })
    }
    /// Heimdall's app restarting: the same stores, a new process.
    fn restart(&mut self) {
        let (client, actions) = (self.w.client.clone(), self.w.actions.clone());
        self.w = Arc::new(Workers::open(&self.dir.path().join("workers.db"), client, actions).unwrap());
        self.w.set_hold_timing(0, 60 * 60 * 1000);
    }
    /// Heimdall's app quitting and starting again as a new process: the same data directory (workers and actions
    /// stores), new objects; the agent side (the sink) keeps what it was given, as Pi's session does.
    fn restart_process(&mut self) {
        t3::workers::new_process_for_tests(&self.dir.path().join("workers.db"));
        let actions = Arc::new(Actions::open(&self.dir.path().join("actions.db")).unwrap());
        actions.attach(self.sink.clone());
        self.w = Arc::new(Workers::open(&self.dir.path().join("workers.db"), self.w.client.clone(), actions).unwrap());
        self.w.set_hold_timing(0, 60 * 60 * 1000);
    }
    /// The app's watcher (event-backed waits and the 30-second pass), until `stop`.
    fn watcher(&self) -> (tokio::sync::watch::Sender<bool>, tokio::task::JoinHandle<()>) {
        let (stop, rx) = tokio::sync::watch::channel(false);
        (stop, tokio::spawn(self.w.clone().watch(self.gate.clone(), rx)))
    }
    async fn until(&self, what: &str, f: impl Fn(&[(String, String)]) -> bool) {
        for _ in 0..200 {
            if f(&self.deliveries()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for {what}: {:?}", self.deliveries());
    }
    fn end_run(&self, thread: &str, status: &str) {
        self.with(thread, |t| {
            let r = t["runs"].as_array_mut().unwrap().last_mut().unwrap();
            r["status"] = json!(status);
            r["completedAt"] = json!(iso(0));
            t["updatedAt"] = json!(iso(0));
        })
    }
    /// Set one run's status (a terminal one also gets its completion time).
    fn set_run(&self, thread: &str, run: &str, status: &str) {
        self.with(thread, |t| {
            let r = t["runs"].as_array_mut().unwrap().iter_mut().find(|r| r["runId"] == run).unwrap();
            r["status"] = json!(status);
            if !ACTIVE.contains(&status) {
                r["completedAt"] = json!(iso(0));
            } else if r["startedAt"].is_null() && status != "queued" {
                r["startedAt"] = json!(iso(0));
            }
            t["updatedAt"] = json!(iso(0));
        })
    }
    fn new_run(&self, thread: &str) {
        self.with(thread, |t| {
            let n = t["runs"].as_array().unwrap().len() + 1;
            let run = format!("run:{}:{n}", t["threadId"].as_str().unwrap());
            let model = t["model"].clone();
            t["runs"].as_array_mut().unwrap().push(json!({"runId":run,"ordinal":n,"status":"running","model":model,"requestedAt":iso(0),"startedAt":iso(0),"completedAt":null}));
        })
    }
    /// One of Toby's own threads with `runs` finished runs and a long history: per run a user message, ten
    /// activity items and an assistant reply.
    fn toby_thread(&self, id: &str, title: &str, runs: usize) {
        let mut items = vec![];
        let mut run_rows = vec![];
        for r in 1..=runs {
            let run = format!("run:{id}:{r}");
            run_rows.push(json!({"runId":run,"ordinal":r,"status":"completed","model":"claude-opus-5-5","requestedAt":iso(-600),"startedAt":iso(-600),"completedAt":iso(-300)}));
            let mut push = |kind: &str, text: String, by: Value| {
                let pos = items.len();
                items.push(json!({"position":pos,"itemId":format!("{id}:i{pos}"),"runId":run,"type":kind,"status":"completed","text":text,"visibility":"local","createdBy":by,"updatedAt":iso(-300)}));
            };
            push("user_message", format!("Question {r} from Toby."), json!("user"));
            for k in 0..10 {
                push("command_execution", format!("$ step {k} of run {r}\nok"), Value::Null);
            }
            push("assistant_message", format!("Answer {r}: done."), json!("agent"));
        }
        // An old background command without its notification: history, never this run's work.
        items.push(json!({"position":items.len(),"itemId":format!("{id}:old-bg"),"runId":format!("run:{id}:1"),"type":"command_execution","status":"completed","text":format!("$ npm run dev\n{}x1. Output …", "Command running in background with ID: "),"visibility":"local","updatedAt":iso(-300)}));
        self.s.threads.lock().unwrap().push(json!({"threadId":id,"projectId":"p-vault","title":title,"model":"claude-opus-5-5","archived":false,"pending":[],"relationshipToParent":null,"updatedAt":iso(-300),"runs":run_rows,"items":items}));
    }
    /// A sub-agent thread (T3 `delegate_task` child) of `parent` with one run in `status` and `pending` request ids.
    fn sub_thread(&self, id: &str, title: &str, parent: &str, status: &str, pending: Value) {
        let run = format!("run:{id}:1");
        self.s.threads.lock().unwrap().push(json!({"threadId":id,"projectId":"p-vault","title":title,"model":"claude-haiku-5-5","archived":false,"pending":pending,
            "relationshipToParent":"subagent","parentThreadId":parent,"updatedAt":iso(0),
            "runs":[{"runId":run,"ordinal":1,"status":status,"model":"claude-haiku-5-5","requestedAt":iso(0),"startedAt":iso(0),"completedAt":null}],"items":[]}));
    }
    async fn delegate(&self, title: &str) -> String {
        let out = self.call("delegate_task", json!({"task":"Benchmark the engines.","title":title,"target":{"model":"claude-opus-5-5","options":{"effort":"high"}},"path":self.dir.path()})).await.unwrap();
        out.split(" as task ").nth(1).unwrap().split(' ').next().unwrap().to_owned()
    }
}

/// Run git in `dir` (tests make their own repositories in the lab's temporary folder).
fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=lab", "-c", "user.email=lab@example.invalid"]).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// "spawning … it should take you like maximum one tool call". The model's provider is found
/// from the catalog; a wrong id answers with the usable models so the next call is right.
#[tokio::test]
async fn delegate_task_starts_a_thread_in_one_call() {
    let l = Lab::new().await;
    let out = l.call("delegate_task", json!({"task":"Find the largest file in ~/Downloads.","title":"Largest download","target":{"model":"claude-haiku-5-5","options":{"effort":"high"}}, "path":l.dir.path()})).await.unwrap();
    assert_eq!(out, "Started 'Largest download' as task mcp:task-0 (claude-haiku-5-5, effort high). Its result arrives as a notice when it is done; end your turn.");
    let launch = &l.calls("t3_thread_launch")[0];
    assert_eq!(launch["modelSelection"], json!({"instanceId":"claudeAgent","model":"claude-haiku-5-5","options":{"effort":"high"}}));
    assert_eq!(launch["runtimeMode"], "full-access");
    assert_eq!(launch["workspaceStrategy"], json!({"type":"root"}));
    assert_eq!(launch["message"], "Find the largest file in ~/Downloads.");
    assert!(launch["title"].as_str().unwrap().starts_with("Largest download [heimdall:"));
    // A replay of the same action answers from the record and never launches twice. (Worktree isolation needs the
    // project root to be a git repository: bug note 02-50-34.)
    git(l.dir.path(), &["init", "-q"]);
    let args = json!({"task":"x","title":"Once","target":{"model":"claude-opus-5-5"},"path":l.dir.path(),"isolation":"worktree","branch":"night-x"});
    let first = l.w.execute("delegate_task", args.clone(), "op-once", &l.p()).await.unwrap();
    assert_eq!(l.w.execute("delegate_task", args, "op-once", &l.p()).await.unwrap(), first);
    assert_eq!(l.calls("t3_thread_launch").len(), 2);
    assert_eq!(l.calls("t3_thread_launch")[1]["workspaceStrategy"], json!({"type":"worktree","baseRef":"HEAD","startFromOrigin":false,"branch":"night-x"}));
    // Wrong ids name the right ones; a disabled provider's copy of a model is no choice.
    let e = l.call("delegate_task", json!({"task":"x","title":"x","target":{"model":"claude-haiku-9"},"path":l.dir.path()})).await.unwrap_err().to_string();
    assert!(e.starts_with("MODEL_UNAVAILABLE: claude-haiku-9") && e.contains("claudeAgent claude-haiku-5-5 — effort low|medium*|high|max") && !e.contains("cursor"), "{e}");
    let e = l.call("delegate_task", json!({"task":"x","title":"x","target":{"model":"claude-opus-5-5","options":{"effort":"extreme"}},"path":l.dir.path()})).await.unwrap_err().to_string();
    assert_eq!(e, "OPTION_INVALID: effort takes one of low|medium|high|xhigh|max|ultracode|ultrathink");
    // The prompt's default target, on T3's current catalog shape: accepted (bug note 2026-10-23T01-29-13).
    l.call("delegate_task", json!({"task":"x","title":"Medium","target":{"model":"claude-opus-5-5","options":{"effort":"medium","fastMode":true}},"path":l.dir.path()})).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch")[2]["modelSelection"], json!({"instanceId":"claudeAgent","model":"claude-opus-5-5","options":{"effort":"medium","fastMode":true}}));
    let e = l.call("delegate_task", json!({"task":"x","title":"x","target":{"model":"claude-opus-5-5","options":{"fastMode":"yes"}},"path":l.dir.path()})).await.unwrap_err().to_string();
    assert_eq!(e, "OPTION_INVALID: fastMode takes true or false");
    let e = l.call("delegate_task", json!({"task":"x","title":"x","target":{"model":"gpt-6-luna","providerInstanceId":"claudeAgent"},"path":l.dir.path()})).await.unwrap_err().to_string();
    assert!(e.starts_with("MODEL_UNAVAILABLE"), "{e}");
    assert_eq!(l.calls("t3_thread_launch").len(), 3, "rejected targets never launch");
    // The default task prompt (docs/skills.md) goes above every brief once set, also in a worktree.
    l.w.set_brief_preamble("Rules every task follows.\n");
    l.call("delegate_task", json!({"task":"Fix it.","title":"Ruled","target":{"model":"claude-opus-5-5"},"path":l.dir.path()})).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch")[3]["message"], format!("Rules every task follows.\n\n{}\n\n---\n\nFix it.", t3::workers::AVOID_APPROVALS));
    l.call("delegate_task", json!({"task":"Fix it.","title":"Ruled tree","target":{"model":"claude-opus-5-5"},"path":l.dir.path(),"isolation":"worktree"})).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch")[4]["message"], format!("Rules every task follows.\n\n{}\n\n---\n\nFix it.", t3::workers::AVOID_APPROVALS));
    // Review 1111: outside the Vault (no Vault CLAUDE.md loads there) the preamble keeps the two rules the Vault's
    // contract carries; inside it, it stays trimmed.
    let vault = l.dir.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::write(vault.join("CLAUDE.md"), "# Vault Agent Contract\n").unwrap();
    l.w.set_outside_vault_rules("- Done means checked the way Toby will meet it.\n", &vault);
    l.call("delegate_task", json!({"task":"Fix it.","title":"Outside","target":{"model":"claude-opus-5-5"},"path":l.dir.path()})).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch")[5]["message"], format!("Rules every task follows.\n- Done means checked the way Toby will meet it.\n\n{}\n\n---\n\nFix it.", t3::workers::AVOID_APPROVALS));
    l.call("delegate_task", json!({"task":"Fix it.","title":"Inside","target":{"model":"claude-opus-5-5"},"path":vault})).await.unwrap();
    let inside = l.calls("t3_thread_launch")[6]["message"].as_str().unwrap().to_owned();
    assert!(inside.starts_with("Rules every task follows.\n\n") && !inside.contains("Done means") && inside.ends_with("Fix it."), "{inside}");
    // A folder no project contains says so.
    let e = l.call("delegate_task", json!({"task":"x","title":"x","target":{"model":"claude-opus-5-5"},"path":"/"})).await.unwrap_err().to_string();
    assert!(e.starts_with("PROJECT_NOT_FOUND: no registered T3 project contains /"), "{e}");
}

/// Bug note 18-32-31, replayed from the benchmark worker of 19 Oct: run 1 ends with three research sub-agents
/// still working ("I'll pick this up when they report"), run 2 ends waiting on a background install, run 3 has the
/// result. Before: two "completed" wakes and five "stuck" wakes. Now: one notice, with run 3's reply.
#[tokio::test]
async fn a_turn_that_waits_on_its_sub_agents_or_background_work_wakes_nothing() {
    let l = Lab::new().await;
    l.w.set_self_close(false); // lane S: this rule is about a finished task that stays open (task_status, a later turn, a cleared island)
    let task = l.delegate("Qwen 27B engine benchmark").await;
    let agents: Vec<String> = ["Research Splash", "Research vllm-metal", "Research oMLX"]
        .iter()
        .map(|t| l.item(&task, "subagent", "running", "", json!({"title":t,"subagentId":format!("node:{t}")})))
        .collect();
    l.item(&task, "command_execution", "failed", "$ ps -o pid -p 38738\nNo such process", json!({}));
    l.item(&task, "assistant_message", "completed", "AllForOne is cleaned and archived. Three research workers are now checking. I'll pick this up when they report.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    assert!(l.deliveries().is_empty(), "{:?}", l.deliveries());
    let status = l.call("task_status", json!({})).await.unwrap();
    assert_eq!(status, format!("taskId · title · state · model:\n{task} · 'Qwen 27B engine benchmark' · waiting on 3 sub-agents · claude-opus-5-5"));
    // Two research agents finish; T3 starts run 2 to read them. It starts an install in the background and ends.
    l.set_item(&task, &agents[0], "completed");
    l.set_item(&task, &agents[1], "completed");
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Subagent \"Research vllm-metal\" finished", json!({}));
    l.item(&task, "command_execution", "failed", "$ sleep 60\nError: Blocked", json!({}));
    l.item(&task, "command_execution", "completed", "$ until grep -q \"^exit\" ~/.cache/engine-compare-vllm/stable/install.log; do sleep 15; done; tail -6 install.log\nCommand running in background with ID: bver2oyer. Output is being written to: /private/tmp/x/tasks/bver2oyer.output. You will be notified when it completes.", json!({}));
    l.item(&task, "assistant_message", "completed", "Waiting on the vllm-metal install and the oMLX research.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert!(l.deliveries().is_empty(), "{:?}", l.deliveries());
    let one = l.call("task_status", json!({"taskId":task})).await.unwrap();
    assert!(one.contains("· waiting on 1 sub-agent and 1 background command") && one.contains("Background: until grep -q \"^exit\""), "{one}");
    assert!(one.ends_with("Latest reply:\nWaiting on the vllm-metal install and the oMLX research."), "{one}");
    // The last agent and the install finish; run 3 has the result.
    l.set_item(&task, &agents[2], "completed");
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Subagent \"Research oMLX\" finished", json!({}));
    l.pass().await;
    l.item(&task, "notification", "completed", "Command \"until grep -q \"^exit\" ~/.cache/engine-compare-vllm/stable/install.log; do sleep 15; do…\" finished", json!({}));
    l.item(&task, "assistant_message", "completed", "Splash 94.5 tok/s at 1 stream, 174 at 8. DFlash2 wins on all three.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("terminal:{task}:run:{task}:3:completed"));
    // The held turns' replies ride before the result, in order (review 21 Oct: no reply is lost).
    assert!(
        got[0].1.starts_with(&format!(
            "Task 'Qwen 27B engine benchmark' ({task}) completed. Final reply:\n\nEarlier turn:\nAllForOne is cleaned and archived. Three research workers are now checking. I'll pick this up when they report.\n\nEarlier turn:\nWaiting on the vllm-metal install and the oMLX research.\n\nLast turn:\nSplash 94.5 tok/s"
        )),
        "{}",
        got[0].1
    );
    assert!(!got.iter().any(|(id, _)| id.starts_with("stuck:")));
    assert!(l.call("task_status", json!({})).await.unwrap().contains("· done ·"));
}

/// Bug note 18-24-56: one failed tool call inside a running task is not a stall; nothing wakes until it ends.
#[tokio::test]
async fn failed_tool_calls_in_a_running_task_wake_nothing() {
    let l = Lab::new().await;
    let task = l.delegate("Engines").await;
    for k in 0..5 {
        l.item(&task, "command_execution", "failed", &format!("$ ls /opt/homebrew/Cellar/splash/1.3.{k}\nNo such file"), json!({}));
        l.pass().await;
    }
    assert!(l.deliveries().is_empty(), "{:?}", l.deliveries());
    l.item(&task, "assistant_message", "completed", "Done despite five failed commands.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1);
    // A failed run is news at once, with its last reply.
    let failing = l.delegate("Fails").await;
    l.item(&failing, "assistant_message", "completed", "Provider error: overloaded.", json!({}));
    l.end_run(&failing, "failed");
    l.pass().await;
    assert!(l.deliveries()[1].1.starts_with("Task 'Fails'") && l.deliveries()[1].1.contains(" failed. Last reply:\n\nProvider error: overloaded."), "{:?}", l.deliveries());
}

/// Children that close without T3 starting another turn still release the held result (after the grace), and
/// background work left running for good (a preview server) is reported after the hold, named.
#[tokio::test]
async fn held_results_are_released_when_children_close_or_the_hold_runs_out() {
    let l = Lab::new().await;
    let task = l.delegate("Research").await;
    let agent = l.item(&task, "subagent", "running", "", json!({"title":"Reader"}));
    l.item(&task, "assistant_message", "completed", "Report written to Assistant/Reports/x.md.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert!(l.deliveries().is_empty());
    l.set_item(&task, &agent, "completed");
    l.pass().await; // children closed: the grace starts
    l.pass().await; // grace 0 in tests: delivered
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    assert!(l.deliveries()[0].1.contains("Final reply:\n\nReport written"));

    let preview = l.delegate("Preview").await;
    l.item(&preview, "command_execution", "completed", "$ npm run dev -- --port 4321\nCommand running in background with ID: b7. Output is being written to: /tmp/b7.output.", json!({}));
    l.item(&preview, "assistant_message", "completed", "Preview at http://localhost:4321.", json!({}));
    l.end_run(&preview, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "held while the background command is fresh");
    l.w.set_hold_timing(0, 0);
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[1].1.contains("completed. It still has background work running: npm run dev -- --port 4321. Final reply:\n\nPreview at http://localhost:4321."), "{}", got[1].1);
    l.w.set_hold_timing(0, 60 * 60 * 1000);

    // A background command the agent killed is closed; an inherited (forked) one is not this thread's work.
    let killed = l.delegate("Killed").await;
    l.item(&killed, "command_execution", "completed", "$ tail -f log\nCommand running in background with ID: bk1. Output …", json!({}));
    l.item(&killed, "command_execution", "completed", "$ old server\nCommand running in background with ID: inh9. Output …", json!({"visibility":"inherited"}));
    l.item(&killed, "dynamic_tool", "completed", "{\n  \"toolName\": \"KillShell\",\n  \"input\": {\"shell_id\": \"bk1\"}\n}", json!({}));
    l.item(&killed, "assistant_message", "completed", "Stopped the log tail.", json!({}));
    l.end_run(&killed, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 3, "{:?}", l.deliveries());
}

/// Day review T3: tasks Heimdall stopped itself sent "interrupted" notices with stale progress lines. task_cancel
/// stops and archives in one call, and the ending wakes nothing; so does an interrupt through t3_call.
#[tokio::test]
async fn own_stops_wake_nothing() {
    let l = Lab::new().await;
    let a = l.delegate("Widget prototype").await;
    l.item(&a, "assistant_message", "completed", "Rewriting the data model, glass panel and widget now…", json!({}));
    let out = l.call("task_cancel", json!({"taskId":a,"reason":"Toby scrapped the widget project."})).await.unwrap();
    assert_eq!(out, "Stopped and archived 'Widget prototype'.");
    assert_eq!(l.calls("t3_thread_interrupt")[0]["reason"], "Toby scrapped the widget project.");
    assert_eq!(l.calls("t3_thread_organize").last().unwrap(), &json!({"threadId":a,"action":"archive"}));
    let b = l.delegate("Widget research").await;
    l.call("t3_call", json!({"tool":"t3_thread_interrupt","args":{"threadId":b}})).await.unwrap();
    l.pass().await;
    l.pass().await;
    assert!(l.deliveries().is_empty(), "{:?}", l.deliveries());
    assert_eq!(l.call("task_status", json!({})).await.unwrap(), format!("taskId · title · state · model:\n{b} · 'Widget research' · interrupted · claude-opus-5-5"));
    // A finished task is only archived; another thread is not Heimdall's to cancel.
    l.end_run(&b, "interrupted");
    assert_eq!(l.call("task_cancel", json!({"taskId":b})).await.unwrap(), "Archived 'Widget research'.");
    assert_eq!(l.call("task_status", json!({})).await.unwrap(), "No open tasks.");
    l.toby_thread("toby", "Toby's research", 1);
    assert!(l.call("task_cancel", json!({"taskId":"toby"})).await.unwrap_err().to_string().starts_with("TASK_NOT_OWNED"));
}

/// Night 8 Nov log sweep, finding 1: the relay archived a finished task with task_cancel and Toby's click for it
/// ("Try int8 once", 02:08:50) went to the archived thread, which T3 refuses (`thread_not_sendable`). A message for
/// Heimdall's own archived task unarchives it and is delivered; Toby's own archived thread keeps T3's refusal.
#[tokio::test]
async fn a_message_for_an_archived_task_unarchives_it_and_is_delivered() {
    let l = Lab::new().await;
    let task = l.delegate("Rerun Nemotron on the Turkish clip").await;
    l.item(&task, "assistant_message", "completed", "Done: WER 0.31 forced Turkish.", json!({}));
    l.end_run(&task, "completed");
    assert_eq!(l.call("task_cancel", json!({"taskId":task,"reason":"Relayed and shown."})).await.unwrap(), "Archived 'Rerun Nemotron on the Turkish clip'.");
    let sent = l.call("t3_thread_send", json!({"threadId":task,"message":"Toby clicked \"Try int8 once\"."})).await.unwrap();
    assert!(sent.starts_with(&format!("Sent to thread {task} (started")), "{sent}");
    assert_eq!(l.calls("t3_thread_organize").last().unwrap(), &json!({"threadId":task,"action":"unarchive"}));
    let sends = l.calls("t3_thread_send");
    assert_eq!(sends.len(), 2, "refused once, then delivered");
    let status = l.call("task_status", json!({})).await.unwrap();
    assert!(status.contains(&task) && status.contains("working"), "the task is followed again: {status}");
    // Its finish wakes the relay as any task's does.
    l.item(&task, "assistant_message", "completed", "int8: WER 0.33.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert!(l.deliveries().iter().any(|d| d.1.contains("int8: WER 0.33.")), "{:?}", l.deliveries());
    // Toby's own archived thread is not Heimdall's to unarchive.
    l.toby_thread("toby", "Toby's research", 1);
    l.with("toby", |t| t["archived"] = json!(true));
    let e = l.call("t3_thread_send", json!({"threadId":"toby","message":"Carry on."})).await.unwrap_err().to_string();
    assert!(e.contains("thread_not_sendable"), "{e}");
    assert_eq!(l.calls("t3_thread_organize").iter().filter(|c| c["action"] == "unarchive").count(), 1);
}

/// Day review T1 ("if I have to wake you up and then tell you to read it and then tell you to
/// answer it like that's just stupid"): a message Heimdall sends into one of Toby's threads wakes it when that run
/// ends, with the reply; the thread stays Toby's (his later runs wake nothing, destructive calls still ask).
#[tokio::test]
async fn a_message_into_tobys_thread_wakes_when_that_run_ends() {
    let l = Lab::new().await;
    l.toby_thread("t-qwen", "Compare Qwen 27B Inference Performance", 14);
    let sent = l.call("t3_thread_send", json!({"threadId":"t-qwen","message":"From Toby: check DFlash2 on every engine. Keep it short."})).await.unwrap();
    assert_eq!(sent, "Sent to thread t-qwen (started, running). Its reply arrives as a notice when this run ends.");
    // The old background command in the history is not this run's work; a sub-agent of this run is.
    let agent = l.item("t-qwen", "subagent", "running", "", json!({"title":"Check oMLX"}));
    l.item("t-qwen", "assistant_message", "completed", "Checking oMLX with a helper; back when it reports.", json!({}));
    l.end_run("t-qwen", "completed");
    l.pass().await;
    assert!(l.deliveries().is_empty(), "waits for its sub-agent: {:?}", l.deliveries());
    l.set_item("t-qwen", &agent, "completed");
    l.new_run("t-qwen");
    l.item("t-qwen", "assistant_message", "completed", "DFlash2 is fastest on Splash and oMLX; vllm-metal has no drafting for Qwen3.8.", json!({}));
    l.end_run("t-qwen", "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].1.starts_with("Thread 'Compare Qwen 27B Inference Performance' (t-qwen), which you sent a message, completed. Final reply:\n\nEarlier turn:\nChecking oMLX with a helper; back when it reports.\n\nLast turn:\nDFlash2 is fastest"), "{}", got[0].1);
    // Toby's next run there is his own business.
    l.new_run("t-qwen");
    l.item("t-qwen", "assistant_message", "completed", "Answer to Toby himself.", json!({}));
    l.end_run("t-qwen", "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    assert_eq!(l.call("task_status", json!({})).await.unwrap(), "No open tasks.", "a watched thread is not a task");
    let e = l.call("t3_call", json!({"tool":"t3_thread_interrupt","args":{"threadId":"t-qwen"}})).await.unwrap_err().to_string();
    assert!(e.starts_with("CONFIRM_REQUIRED"), "{e}");
    // A steer into his running turn follows that turn.
    l.new_run("t-qwen");
    let steered = l.call("t3_thread_send", json!({"threadId":"t-qwen","message":"Also note the cache.","mode":"steer"})).await.unwrap();
    assert!(steered.contains("(steered, running)"), "{steered}");
    l.item("t-qwen", "assistant_message", "completed", "Cache noted.", json!({}));
    l.end_run("t-qwen", "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 2);
    assert!(l.deliveries()[1].1.contains("Final reply:\n\nCache noted."));
}

/// Bug notes 18-17-04 and 18-29-07: checking three of Toby's threads took seven calls (project list, thread list,
/// tool detail, three reads guessing afterPosition from itemCount), each read carrying ten runs and eighteen thread
/// fields. Now one call returns each thread's state line and its latest messages, whole.
#[tokio::test]
async fn reading_three_threads_is_one_compact_call() {
    let l = Lab::new().await;
    for (id, title, runs) in [("t-heim", "Resume Heimdall Project Work", 40), ("t-mob", "Mobius", 25), ("t-qwen", "Compare Qwen 27B", 14)] {
        l.toby_thread(id, title, runs);
    }
    // MCP audit (i): the latest message of each by default.
    let short = l.call("t3_thread_read", json!({"threadIds":["t-heim","t-mob","t-qwen"]})).await.unwrap();
    assert!(short.contains("\nAnswer 40: done.") && !short.contains("Answer 39") && !short.contains("Question 40"), "{short}");
    let out = l.call("t3_thread_read", json!({"threadIds":["t-heim","t-mob","t-qwen"],"last":3})).await.unwrap();
    let sections: Vec<&str> = out.split("\n\n'").collect();
    assert_eq!(sections.len(), 3, "{out}");
    assert!(out.starts_with("'Resume Heimdall Project Work' · completed · updated 5 min ago · claude-opus-5-5 [thread t-heim]\nAssistant, "), "{out}");
    // The last three messages, oldest first: the 40th question, the 39th and 40th answers.
    let heim = sections[0];
    let a39 = heim.find("Answer 39: done.").unwrap();
    let q40 = heim.find("Question 40 from Toby.").unwrap();
    let a40 = heim.find("Answer 40: done.").unwrap();
    assert!(a39 < q40 && q40 < a40, "{heim}");
    assert!(heim.contains("\nToby, "), "{heim}");
    for noise in ["recentRuns", "runId", "providerInstanceId", "creationSource", "sourceThreadId", "visibility", "itemCount", "\"", "{"] {
        assert!(!out.contains(noise), "{noise} reached the agent: {out}");
    }
    assert!(out.len() < 1200, "{} bytes", out.len());
    // last picks how many; details adds runs and settings only on request.
    let one = l.call("t3_thread_read", json!({"threadId":"t-mob","last":1})).await.unwrap();
    assert!(one.ends_with("\nAnswer 25: done.") && !one.contains("Runs"), "{one}");
    let detailed = l.call("t3_thread_read", json!({"threadId":"t-mob","last":1,"details":true})).await.unwrap();
    assert!(detailed.contains("\nRuns, newest first:\n- #25 completed") && detailed.contains("Settings: project p-vault"), "{detailed}");
    // The activity view: the newest items, one line each, and the whole text of one by its id.
    let activity = l.call("t3_thread_read", json!({"threadId":"t-qwen","view":"activity","last":3})).await.unwrap();
    let lines: Vec<&str> = activity.lines().skip(2).collect();
    assert_eq!(lines.len(), 3, "{activity}");
    assert_eq!(lines[2], "#168 command execution: $ npm run dev [item t-qwen:old-bg]", "{activity}");
    let whole = l.call("t3_thread_read", json!({"threadId":"t-qwen","itemId":"t-qwen:old-bg"})).await.unwrap();
    assert!(whole.ends_with("[thread t-qwen]\ncommand execution:\n$ npm run dev\nCommand running in background with ID: x1. Output …"), "{whole}");
    assert!(l.call("t3_thread_read", json!({"threadId":"t-qwen","threadIds":["t-mob"]})).await.is_err(), "one selector");
    // Through t3_call the raw read is compact too: no runs, no thread metadata.
    let raw = l.call("t3_call", json!({"tool":"t3_thread_read","args":{"threadId":"t-qwen","view":"activity","afterPosition":160,"limit":3,"runLimit":10}})).await.unwrap();
    assert!(raw.starts_with("'Compare Qwen 27B' · completed [thread t-qwen]\n#161 ") && !raw.contains("run:") && !raw.contains("model"), "{raw}");
}

/// A newest message larger than the read budget comes back as far as it fits, with the call that continues it; the
/// pages join exactly (Polish letters and emoji intact).
#[tokio::test]
async fn a_huge_latest_message_continues_exactly() {
    let l = Lab::new().await;
    l.toby_thread("t-big", "Big report", 2);
    let report = format!("Raport: zażółć gęślą jaźń 😀.\n\n{}\n\nKoniec.", "Akapit z emoji 🧪 i łódź. ".repeat(4000));
    l.with("t-big", |t| {
        let pos = t["items"].as_array().unwrap().len();
        t["items"].as_array_mut().unwrap().push(json!({"position":pos,"itemId":"t-big:report","runId":"run:t-big:2","type":"assistant_message","status":"completed","text":report,"visibility":"local","updatedAt":iso(-60)}));
    });
    let first = l.call("t3_thread_read", json!({"threadId":"t-big","last":2})).await.unwrap();
    // MCP audit (i): each message is cut at 4,000 characters, so the earlier one fits beside it.
    let (body, more) = first.rsplit_once("\n… cut at 4,000 characters; read on: t3_thread_read ").expect("a continuation");
    assert!(!first.contains("did not fit"), "{first}");
    let body = body.rsplit_once("Assistant, ").unwrap().1.split_once(":\n").unwrap().1;
    assert!(body.chars().count() <= 4000 && body.chars().count() > 3500, "{}", body.chars().count());
    let offset: u64 = more.rsplit("textOffset: ").next().unwrap().split('}').next().unwrap().parse().unwrap();
    let mut joined = body.to_owned();
    let mut next = Some(offset);
    while let Some(o) = next {
        let page = l.call("t3_thread_read", json!({"threadId":"t-big","itemId":"t-big:report","view":"messages","textOffset":o})).await.unwrap();
        let (text, more) = match page.rsplit_once("\nMore: t3_thread_read ") { Some((t, m)) => (t.to_owned(), Some(m.to_owned())), None => (page.clone(), None) };
        joined.push_str(text.split_once("assistant message:\n").unwrap().1);
        next = more.map(|m| m.rsplit("textOffset: ").next().unwrap().split('}').next().unwrap().parse().unwrap());
    }
    assert_eq!(joined, report.trim());
}

/// "List active threads with one-line status" (18-29-07): every project in one call, active first, sub-agents out.
#[tokio::test]
async fn thread_list_is_one_line_per_thread_active_first() {
    let l = Lab::new().await;
    l.toby_thread("t-old", "Old finished thread", 1);
    l.toby_thread("t-run", "Mobius", 2);
    l.new_run("t-run");
    l.toby_thread("t-sub", "Port Vella ASR into Mobius", 1);
    l.with("t-sub", |t| t["relationshipToParent"] = json!("subagent"));
    let mine = l.delegate("Live dashboard").await;
    let out = l.call("t3_thread_list", json!({})).await.unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "3 threads, active first:", "{out}");
    assert!(lines[1].starts_with("'") && lines[1].contains(" · running · ") && lines[2].contains(" · running · "), "{out}");
    assert!(out.contains(&format!("'Live dashboard' · running · just now · your task [thread {mine}]")), "{out}");
    assert!(lines[3].starts_with("'Old finished thread' · completed · 5 min ago [thread t-old]"), "{out}");
    assert!(!out.contains("Vella"), "sub-agents are their parent's business: {out}");
    assert_eq!(l.call("t3_thread_list", json!({"query":"Mobius"})).await.unwrap(), "1 thread, active first:\n'Mobius' · running · 5 min ago [thread t-run]");
    assert_eq!(l.call("t3_thread_list", json!({"query":"zzz"})).await.unwrap(), "No threads with \"zzz\" in the title.");
}

/// Review 20 Oct (item 5): a result held for a sub-agent that never finishes, or that waits on a question nobody
/// answers, was held forever. At the hold limit it is delivered naming what it still waits on; the task stays
/// followed, so the turn that later reads the sub-agent brings the real result; a watched thread stays watched until
/// then, and following ends quietly when the sub-agent closes without such a turn.
#[tokio::test]
async fn a_stuck_sub_agent_holds_a_result_only_until_the_hold_limit() {
    let l = Lab::new().await;
    let task = l.delegate("Research").await;
    let agent = l.item(&task, "subagent", "running", "", json!({"title":"Reader"}));
    l.item(&task, "assistant_message", "completed", "Two findings so far; the reader is still going.", json!({}));
    l.end_run(&task, "completed");
    for _ in 0..3 {
        l.pass().await;
    }
    assert!(l.deliveries().is_empty(), "within the hold: {:?}", l.deliveries());
    l.w.set_subagent_hold(0);
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    // Integrated review, 15 Dec: a turn still waiting on its own sub-agent is progress, an event for the agent: never a
    // result to say, never a told-once milestone.
    assert_eq!(got[0].0, format!("progress:{task}:run:{task}:1:completed"));
    assert_eq!(l.w.told_state(&format!("terminal:{task}:run:{task}:1:completed")).unwrap(), None, "no milestone for progress");
    assert!(
        got[0].1.starts_with(&format!("Task 'Research' ({task}) completed. It is still waiting on sub-agent 'Reader'; a later result may follow. Final reply:\n\nTwo findings so far")),
        "{}",
        got[0].1
    );
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "one notice per held turn: {:?}", l.deliveries());
    assert!(l.call("task_status", json!({})).await.unwrap().contains("· waiting on 1 sub-agent ·"));
    // The reader finishes; T3's turn that reads it is the real result.
    l.set_item(&task, &agent, "completed");
    l.new_run(&task);
    l.item(&task, "assistant_message", "completed", "All five findings, final.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 2, "{:?}", l.deliveries());
    assert!(l.deliveries()[1].1.contains(" completed. Final reply:\n\nAll five findings, final."), "{}", l.deliveries()[1].1);
    assert!(l.deliveries()[1].0.starts_with(&format!("terminal:{task}:")), "the real result is a result: {:?}", l.deliveries()[1]);
    assert_eq!(l.w.told_state(&l.deliveries()[1].0).unwrap().as_deref(), Some("pending"), "told once, as its own milestone");

    // A watched thread of Toby's: delivered at the limit, still followed for the turn that reads the sub-agent.
    l.toby_thread("t-w", "Toby's research", 2);
    l.call("t3_thread_send", json!({"threadId":"t-w","message":"Check the cache too."})).await.unwrap();
    let helper = l.item("t-w", "subagent", "running", "", json!({"title":"Cache check"}));
    l.item("t-w", "assistant_message", "completed", "Started a cache check.", json!({}));
    l.end_run("t-w", "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 3, "{:?}", l.deliveries());
    assert!(l.deliveries()[2].1.contains("which you sent a message, completed. It is still waiting on sub-agent 'Cache check'"), "{}", l.deliveries()[2].1);
    l.set_item("t-w", &helper, "completed");
    l.new_run("t-w");
    l.item("t-w", "assistant_message", "completed", "Cache is cold on first run.", json!({}));
    l.end_run("t-w", "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 4, "{:?}", l.deliveries());
    assert!(l.deliveries()[3].1.contains("Final reply:\n\nCache is cold on first run."));
    l.new_run("t-w");
    l.item("t-w", "assistant_message", "completed", "Toby's own next answer.", json!({}));
    l.end_run("t-w", "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 4, "Toby's later runs are his own: {:?}", l.deliveries());

    // Worst case: the sub-agent closes after the limit and T3 starts no turn: no second notice, and the watch ends.
    l.toby_thread("t-q", "Quiet one", 1);
    l.call("t3_thread_send", json!({"threadId":"t-q","message":"One more check."})).await.unwrap();
    let quiet = l.item("t-q", "subagent", "running", "", json!({"title":"Check"}));
    l.item("t-q", "assistant_message", "completed", "Checking.", json!({}));
    l.end_run("t-q", "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 5);
    assert!(l.deliveries()[4].0.starts_with("progress:t-q:"), "released as progress: {:?}", l.deliveries()[4]);
    l.set_item("t-q", &quiet, "completed");
    for _ in 0..3 {
        l.pass().await;
    }
    assert_eq!(l.deliveries().len(), 5, "{:?}", l.deliveries());
    assert!(!l.deliveries().iter().any(|(id, _)| id.starts_with("terminal:t-q:")), "never repeated as a result: {:?}", l.deliveries());
    l.new_run("t-q");
    l.item("t-q", "assistant_message", "completed", "Toby asked something else.", json!({}));
    l.end_run("t-q", "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 5, "no longer watched: {:?}", l.deliveries());
}

/// Bug note 2026-10-28T02-20-08: T3 still counted a pending request on a task whose run had completed (no request id
/// listed), and an approval notice for that finished run came out beside its result. A running turn's approval is
/// reported; a finished one's leftover count is not.
#[tokio::test]
async fn a_finished_runs_leftover_pending_count_is_no_approval() {
    let l = Lab::new().await;
    let task = l.delegate("Technics manual").await;
    l.item(&task, "approval_request", "waiting", "", json!({}));
    l.with(&task, |t| t["approvals"] = json!(1));
    l.pass().await;
    let approvals = |l: &Lab| l.deliveries().into_iter().filter(|(id, _)| id.starts_with("approval:")).count();
    assert_eq!(approvals(&l), 1, "a running turn's approval: {:?}", l.deliveries());
    l.item(&task, "assistant_message", "completed", "Manual delivered.", json!({}));
    l.end_run(&task, "completed");
    l.new_run(&task);
    l.item(&task, "assistant_message", "completed", "Moved it to Downloads.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(approvals(&l), 1, "no approval for a finished run: {:?}", l.deliveries());
    assert!(l.deliveries().iter().any(|(id, _)| id.starts_with("terminal:")), "{:?}", l.deliveries());
}

/// Bug notes 2026-11-02T16-05-08 and 16-19-09 ('Report: how IDOL works', 'Audit T3'): the task's last command tripped
/// Claude's rm check, Heimdall's hook answered, and T3 kept the approval "pending" after the run completed. Reading
/// that thread's pending requests failed (the renamed T3 tool), so the scan stopped before the terminal notice and
/// task_status said "done · waits on a question or approval". A completed run always wakes with its reply, whatever
/// leftover request T3 still counts, and nothing calls it waiting.
#[tokio::test]
async fn a_completed_run_with_a_leftover_approval_still_wakes_with_its_reply() {
    let l = Lab::new().await;
    let task = l.delegate("Report: how IDOL works").await;
    l.item(&task, "command_execution", "completed", "$ du -sh /tmp/idol && rm -rf /tmp/idol", json!({}));
    l.item(&task, "approval_request", "waiting", "du -sh /tmp/idol && rm -rf /tmp/idol", json!({}));
    l.with(&task, |t| t["approvals"] = json!(1));
    l.s.fail_requests.store(true, std::sync::atomic::Ordering::Release);
    l.item(&task, "assistant_message", "completed", "The IDOL report is ready.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    let got = l.deliveries();
    assert!(got.iter().any(|(id, text)| id.starts_with("terminal:") && text.contains("The IDOL report is ready.")), "{got:?}");
    assert!(!got.iter().any(|(id, _)| id.starts_with("approval:") || id.starts_with("question:")), "{got:?}");
    // Its leftover approval is not listed as a question and is no wait: the cleared island archives it.
    l.s.fail_requests.store(false, std::sync::atomic::Ordering::Release);
    assert!(l.w.clear_task(&task).unwrap());
    assert_eq!(l.w.archive_cleared().await.unwrap(), vec!["Report: how IDOL works".to_string()]);
    let status = l.call("task_status", json!({"taskId":task})).await.unwrap();
    assert!(status.contains("· done ·") && !status.contains("waits on"), "{status}");
}

/// Review 20 Oct (item 5) reported a sub-agent thread's question or approval as its task's. Toby, 14 Dec 18:10
/// ("Workers manage their own T3 subagents ... Keep child execution and results with parent."): a task's sub-agent,
/// and that sub-agent's own, keep their questions and approvals with the task. Nothing of them reaches the relay, not
/// the request, its text or the task's name, and no question card of theirs is read. Sub-agents of Toby's threads
/// are his. The relay's own `delegate_task` job is a job Heimdall manages directly, and its question still
/// reaches the relay when its island is bound. The task's own result still comes once its sub-agent is done.
#[tokio::test]
async fn a_sub_agents_question_or_approval_stays_with_its_task() {
    let l = Lab::new().await;
    let task = l.delegate("Engine research").await;
    let check = l.item(&task, "subagent", "running", "", json!({"title":"Check oMLX"}));
    l.item(&task, "assistant_message", "completed", "Waiting on the oMLX check.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert!(l.deliveries().is_empty());
    l.sub_thread("c-omlx", "Check oMLX", &task, "waiting", json!(["req-1"]));
    l.with("c-omlx", |t| t["creationSource"] = json!("mcp"));
    // A running intermediate sub-agent (not in the waiting list) whose own sub-agent waits on an approval.
    l.sub_thread("c-mid", "Survey", &task, "running", json!([]));
    l.sub_thread("c-deep", "Install probe", "c-mid", "waiting", json!([]));
    l.item("c-deep", "approval_request", "waiting", "rm -rf $VM/disk.img\nDangerous rm operation", json!({}));
    // A third level, asking a question of its own.
    l.sub_thread("c-deeper", "Disk check", "c-deep", "waiting", json!(["req-7"]));
    l.with("c-deeper", |t| t["creationSource"] = json!("mcp"));
    // A sub-agent of one of Toby's own threads is his business.
    l.toby_thread("t-own", "Toby's thread", 1);
    l.sub_thread("c-toby", "His helper", "t-own", "waiting", json!(["req-9"]));
    let pending_reads = |l: &Lab| l.calls("t3_pending_request").iter().chain(l.calls("t3_call").iter()).filter(|a| a.to_string().contains("c-omlx") || a.to_string().contains("c-deep")).count();
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert!(got.is_empty(), "nested and deeper sub-agents wake nothing: {got:?}");
    assert_eq!(pending_reads(&l), 0, "no question card of a nested sub-agent is read");
    assert_eq!(l.w.worker_surface("c-omlx").unwrap(), Some(false));
    assert_eq!(l.w.worker_surface("c-deeper").unwrap(), Some(false));
    // Nothing in flight, nothing listed: a settled task costs no sweep.
    let lists = l.calls("t3_thread_list").len();
    // The delegated sub-agent's own thread ends with its item. While it waited, its task was rightly kept open for it
    // (`live_delegated`), and that keep lists threads every pass.
    l.set_item(&task, &check, "completed");
    l.with("c-omlx", |t| t["pending"] = json!([]));
    l.set_run("c-omlx", "run:c-omlx:1", "completed");
    l.item(&task, "notification", "completed", "Subagent \"Check oMLX\" finished", json!({}));
    l.new_run(&task);
    l.item(&task, "assistant_message", "completed", "oMLX wins.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    assert!(l.deliveries().iter().any(|(_, t)| t.contains("Final reply:\n\nEarlier turn:\nWaiting on the oMLX check.\n\nLast turn:\noMLX wins.")), "{:?}", l.deliveries());
    assert!(lists > 0, "swept while the task was in flight");
    let before = l.calls("t3_thread_list").len();
    l.pass().await;
    assert_eq!(l.calls("t3_thread_list").len(), before, "no sweep once the task is settled");
    // It asks again after its task closed: still the task's, never the relay's.
    l.with("c-omlx", |t| t["pending"] = json!(["req-1"]));
    l.set_run("c-omlx", "run:c-omlx:1", "waiting");
    // The observer's first pass in a process is its silent baseline (E7.4): it records every wait it sees as told.
    // Taken here, before the relay's job asks, so the request below is news (the worker passes above never observe).
    l.w.observe_for_tests(&l.p()).await.unwrap();
    // The relay's own job, bound to an island, asks: that question is the relay's (a job it manages directly).
    l.toby_thread("relay", t3::observer::RELAY_TITLES[1], 1);
    let job = "thread:delegated-task:relay-job";
    l.sub_thread(job, "Relay's own job", "relay", "waiting", json!(["req-3"]));
    l.with(job, |t| t["creationSource"] = json!("mcp"));
    l.w.set_island_threads(&[job.into(), "c-omlx".into(), "c-deeper".into()]).unwrap();
    rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap().execute("UPDATE observer_meta SET value=value-60000 WHERE key='last_wake'", []).unwrap();
    l.w.observe_for_tests(&l.p()).await.unwrap();
    l.w.observe_for_tests(&l.p()).await.unwrap();
    l.pass().await;
    let got = l.deliveries();
    assert!(got.iter().any(|(_, t)| t.contains(&format!("[thread {job}, request req-3]")) && t.contains("Which relay step first?")), "the relay's direct job, with its own question: {got:?}");
    for private in ["c-omlx", "c-deep", "c-toby", "req-1", "req-7", "req-9", "Which engine first", "Install probe", "Disk check", "rm -rf"] {
        assert!(!got.iter().any(|(id, t)| id.contains(private) || t.contains(private)), "{private} leaked: {got:?}");
    }
    assert_eq!(l.w.worker_surface(job).unwrap(), Some(true));
}

/// Review 20 Oct (t3_thread_send): a queued message runs after the thread's current turn, whose ending is not its
/// reply. Installed T3: the send returns the queued run; a run held in the queue does not count for the thread's
/// status, so the current turn's end showed as "completed". The reply is that run's own; a message Toby queues
/// behind it does not delay or replace it. The promise says what happens.
#[tokio::test]
async fn a_queued_message_is_answered_by_its_own_turn() {
    let l = Lab::new().await;
    l.toby_thread("t-busy", "Busy thread", 2);
    l.new_run("t-busy");
    l.item("t-busy", "assistant_message", "completed", "Toby's turn, half way.", json!({}));
    let sent = l.call("t3_thread_send", json!({"threadId":"t-busy","message":"After this, summarize.","mode":"queue"})).await.unwrap();
    assert_eq!(sent, "Sent to thread t-busy (queued, queued). It waits behind the thread's current turn; its reply arrives as a notice when that queued turn ends. Queued run run:t-busy:4: t3_call with t3_queue (action edit or cancel) and this queuedRunId changes or takes it back.");
    let mine = "run:t-busy:4";
    // The queue is held: Toby's turn ends, and the thread shows "completed" from it.
    l.with("t-busy", |t| t["runs"][3]["queueHeld"] = json!(true));
    l.item_in("t-busy", "run:t-busy:3", "assistant_message", "completed", "Toby's turn, done.", json!({}));
    l.set_run("t-busy", "run:t-busy:3", "completed");
    l.pass().await;
    l.pass().await;
    assert!(l.deliveries().is_empty(), "Toby's turn is not the reply: {:?}", l.deliveries());
    // The queue resumes; Toby queues another message behind Heimdall's while it runs.
    l.with("t-busy", |t| t["runs"][3]["queueHeld"] = json!(false));
    l.set_run("t-busy", mine, "running");
    l.pass().await;
    l.with("t-busy", |t| t["runs"].as_array_mut().unwrap().push(json!({"runId":"run:t-busy:5","ordinal":5,"status":"queued","model":"claude-opus-5-5","requestedAt":iso(-1),"startedAt":null,"completedAt":null})));
    l.item_in("t-busy", mine, "assistant_message", "completed", "Summary: three engines, DFlash2 fastest.", json!({}));
    l.set_run("t-busy", mine, "completed");
    l.set_run("t-busy", "run:t-busy:5", "running");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("terminal:t-busy:{mine}:completed"));
    assert!(got[0].1.contains("which you sent a message, completed. Final reply:\n\nSummary: three engines, DFlash2 fastest."), "{}", got[0].1);
    l.item_in("t-busy", "run:t-busy:5", "assistant_message", "completed", "Toby's queued answer.", json!({}));
    l.set_run("t-busy", "run:t-busy:5", "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
}

/// The prompt sends a later request to a running task with mode queue. T3 starts the queued turn the moment the current
/// one ends, so the thread never showed that turn finished and its result was lost. Both results arrive, in order.
#[tokio::test]
async fn a_message_queued_into_a_task_keeps_the_current_result() {
    let l = Lab::new().await;
    let task = l.delegate("Engines").await;
    l.pass().await;
    let sent = l.call("t3_thread_send", json!({"threadId":task,"message":"Then compare memory use.","mode":"queue"})).await.unwrap();
    assert!(sent.contains("(queued, queued)") && sent.contains("when that queued turn ends"), "{sent}");
    l.pass().await;
    let first = format!("run:{task}:1");
    let queued = format!("run:{task}:2");
    l.item_in(&task, &first, "assistant_message", "completed", "Speeds: Splash 94 tok/s.", json!({}));
    l.set_run(&task, &first, "completed");
    l.set_run(&task, &queued, "running");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("terminal:{task}:{first}:completed"));
    assert!(got[0].1.contains("completed. Final reply:\n\nSpeeds: Splash 94 tok/s."), "{}", got[0].1);
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1);
    l.item_in(&task, &queued, "assistant_message", "completed", "Memory: Splash 18 GB.", json!({}));
    l.set_run(&task, &queued, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[1].1.contains("Final reply:\n\nMemory: Splash 18 GB."), "{}", got[1].1);
}

/// Review 20 Oct (t3_thread_send): the direct path (reads and idempotent calls) skipped the watch and the adoption.
/// The installed T3 marks send, launch and fork destructive; a build marking send idempotent must still be followed.
#[tokio::test]
async fn a_send_is_followed_whatever_its_annotations_say() {
    let l = Lab::new().await;
    l.s.idempotent_send.store(true, std::sync::atomic::Ordering::Relaxed);
    l.toby_thread("t-x", "Toby's thread", 1);
    let sent = l.call("t3_call", json!({"tool":"t3_thread_send","args":{"threadId":"t-x","message":"Status?"}})).await.unwrap();
    assert!(sent.ends_with("Its reply arrives as a notice when this run ends."), "{sent}");
    l.item("t-x", "assistant_message", "completed", "All green.", json!({}));
    l.end_run("t-x", "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    assert!(l.deliveries()[0].1.contains("Final reply:\n\nAll green."));
}

/// Bug note 19-19-06, replayed from the installed T3's thread "Research: best tiny decider model to train" (20 Oct
/// 19:15–19:20). Three Claude background sub-agents; the first one's notification starts run 2; the other two close
/// during run 2, which ends "still waiting on the vision/omni model sweep" 3 s after that sweep closed. T3 queues
/// run 3 ("Background activity updated") 2 ms before run 2 ends, so run 2 looked like a turn with a message queued
/// behind it, and its progress line woke Heimdall as "completed". Now: one notice, run 3's result. The same when T3
/// requests run 3 just after run 2 ends, or the scan sees run 3's notification already.
#[tokio::test]
async fn a_turn_whose_sub_agents_finished_meanwhile_is_not_the_result() {
    for case in ["queued-before-end", "requested-after-end", "notification-seen"] {
        let l = Lab::new().await;
        // The real grace (45 s): T3's turn arrives within it.
        l.w.set_hold_timing(45_000, 60 * 60 * 1000);
        let task = l.delegate("Research: best tiny decider model to train").await;
        let [text, vision, tune] = ["Research tiny text LLMs on HF", "Research tiny vision/omni models", "Research fine-tuning approach"]
            .map(|t| l.item(&task, "subagent", "running", "", json!({"title":t,"subagentId":format!("node:{t}")})));
        l.item(&task, "assistant_message", "completed", "Local reading is done. I'm waiting on the three research workers before writing the file.", json!({}));
        l.end_run(&task, "completed");
        l.pass().await;
        assert!(l.deliveries().is_empty(), "{case}: {:?}", l.deliveries());
        // The text agent finishes; its notification starts run 2 (followed while it runs).
        l.set_item(&task, &text, "completed");
        l.new_run(&task);
        l.item(&task, "notification", "completed", "Subagent \"Research tiny text LLMs on HF\" finished", json!({}));
        l.pass().await;
        // The other two close while run 2 runs; run 2 ends without the vision result.
        l.set_item(&task, &tune, "completed");
        l.item(&task, "reasoning", "completed", "While waiting on the vision agent, I'm noting licensing.", json!({}));
        l.set_item(&task, &vision, "completed");
        l.item(&task, "assistant_message", "completed", "Two of the three research workers are back. Still waiting on the vision/omni model sweep before writing the file.", json!({}));
        let r2 = format!("run:{task}:2");
        let r3 = match case {
            "requested-after-end" => {
                l.set_run(&task, &r2, "completed");
                l.pass().await;
                l.pass().await;
                assert!(l.deliveries().is_empty(), "{case}: {:?}", l.deliveries());
                l.new_run(&task);
                format!("run:{task}:3")
            }
            _ => {
                let r3 = l.queue_run(&task);
                l.set_run(&task, &r2, "completed");
                if case == "notification-seen" {
                    l.item_in(&task, &r3, "notification", "completed", "Background activity updated", json!({}));
                }
                l.pass().await;
                l.pass().await;
                assert!(l.deliveries().is_empty(), "{case}: {:?}", l.deliveries());
                r3
            }
        };
        if case != "notification-seen" {
            l.item_in(&task, &r3, "notification", "completed", "Background activity updated", json!({}));
        }
        l.set_run(&task, &r3, "running");
        l.pass().await;
        assert!(l.deliveries().is_empty(), "{case}: {:?}", l.deliveries());
        assert!(l.call("task_status", json!({})).await.unwrap().contains("· working ·"), "{case}");
        l.item_in(&task, &r3, "assistant_message", "completed", "I recommend fine-tuning the current model again rather than switching.", json!({}));
        l.set_run(&task, &r3, "completed");
        l.pass().await;
        l.pass().await;
        let got = l.deliveries();
        assert_eq!(got.len(), 1, "{case}: {got:?}");
        assert_eq!(got[0].0, format!("terminal:{task}:{r3}:completed"), "{case}");
        // Both progress turns ride before the result, in order: nothing they said is lost.
        assert!(
            got[0].1.contains("completed. Final reply:\n\nEarlier turn:\nLocal reading is done. I'm waiting on the three research workers before writing the file.\n\nEarlier turn:\nTwo of the three research workers are back. Still waiting on the vision/omni model sweep before writing the file.\n\nLast turn:\nI recommend fine-tuning"),
            "{case}: {}",
            got[0].1
        );
    }
}

/// The other side of the same rule: a sub-agent the turn waited for (launched and finished inside it, the parent
/// idle meanwhile) is the turn's own business, and its result goes out at once. A background sub-agent the turn
/// launched and worked beside, finishing just before the turn ends with no turn from T3 after it (the parent read it
/// in the turn), is delivered after the short grace.
#[tokio::test]
async fn sub_agents_a_turn_waited_for_or_read_itself_delay_nothing_for_long() {
    let l = Lab::new().await;
    let task = l.delegate("Quick check").await;
    let fg = l.item(&task, "subagent", "running", "", json!({"title":"Look up the licence"}));
    l.set_item(&task, &fg, "completed");
    l.item(&task, "assistant_message", "completed", "MIT.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());

    let bg = l.delegate("Beside").await;
    let helper = l.item(&bg, "subagent", "running", "", json!({"title":"Helper"}));
    l.item(&bg, "command_execution", "completed", "$ ls\nok", json!({}));
    l.set_item(&bg, &helper, "completed");
    l.item(&bg, "assistant_message", "completed", "Helper's answer folded in: done.", json!({}));
    l.end_run(&bg, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "within the grace: {:?}", l.deliveries());
    l.pass().await;
    assert_eq!(l.deliveries().len(), 2, "{:?}", l.deliveries());
    assert!(l.deliveries()[1].1.contains("Final reply:\n\nHelper's answer folded in: done."));
}

/// Replayed from "Heimdall launch: competitors, pricing, name ideas" (20 Oct 19:13–19:34): Heimdall sends Toby's new
/// direction into its task, and the task resumes its finished pricing worker with SendMessage. Claude re-opens the
/// same sub-agent item at its old position, so following the activity from the cursor never sees it open again; the
/// turn that ends "it's revising pricing.md now" is not the result. The turn after the worker finishes is.
#[tokio::test]
async fn a_resumed_sub_agent_holds_its_task_again() {
    let l = Lab::new().await;
    let task = l.delegate("Heimdall launch: competitors, pricing, name ideas").await;
    let pricing = l.item(&task, "subagent", "running", "", json!({"title":"Pricing research"}));
    let names = l.item(&task, "subagent", "running", "", json!({"title":"Name candidates research"}));
    l.item(&task, "assistant_message", "completed", "Two research workers are running.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.set_item(&task, &pricing, "completed");
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Subagent \"Pricing research\" finished", json!({}));
    l.item(&task, "assistant_message", "completed", "Pricing file is in. One worker is still running.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert!(l.deliveries().is_empty(), "{:?}", l.deliveries());
    l.set_item(&task, &names, "completed");
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Subagent \"Pricing research\" and subagent \"Name candidates research\" finished", json!({}));
    l.item(&task, "assistant_message", "completed", "Pricing and names are in.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    // Toby's new direction; the task resumes the pricing worker.
    l.call("t3_thread_send", json!({"threadId":task,"message":"More from Toby (19:19), use it in pricing.md."})).await.unwrap();
    l.item(&task, "dynamic_tool", "completed", "{\n  \"toolName\": \"SendMessage\",\n  \"input\": {\"to\": \"a3eb6be0adc11a3b7\"},\n  \"output\": {\"success\": true, \"message\": \"Resuming agent a3eb6be\", \"resumedAgentId\": \"a3eb6be0adc11a3b7\"}\n}", json!({}));
    l.reopen(&task, &pricing);
    l.item(&task, "assistant_message", "completed", "I've sent Toby's new direction to the pricing worker, and it's revising pricing.md now.", json!({}));
    l.end_run(&task, "completed");
    for _ in 0..3 {
        l.pass().await;
    }
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    assert!(l.call("task_status", json!({})).await.unwrap().contains("waiting on 1 sub-agent"));
    l.set_item(&task, &pricing, "completed");
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Subagent \"Pricing research\" finished", json!({}));
    l.item(&task, "assistant_message", "completed", "Pricing is done with Toby's direction.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(
        got[0].1.contains("Final reply:\n\nEarlier turn:\nTwo research workers are running.\n\nEarlier turn:\nPricing file is in. One worker is still running.\n\nLast turn:\nPricing and names are in."),
        "{}",
        got[0].1
    );
    // Delivered turns never ride again: only the turn held for the resumed worker comes before this one.
    assert!(
        got[1].1.contains("Final reply:\n\nEarlier turn:\nI've sent Toby's new direction to the pricing worker, and it's revising pricing.md now.\n\nLast turn:\nPricing is done with Toby's direction."),
        "{}",
        got[1].1
    );
}

/// The pending case of 20 Oct 19:24: Heimdall stopped with "Heimdall launch" held for its sub-agent "Names second
/// pass (Opus)", and "Heimdall landing page prototype" still running. Both finished while Heimdall was off. After
/// the restart each result arrives once, the final one, and nothing more follows.
#[tokio::test]
async fn results_held_or_running_at_a_stop_arrive_once_after_the_restart() {
    let mut l = Lab::new().await;
    let launch = l.delegate("Heimdall launch: competitors, pricing, name ideas").await;
    let second = l.item(&launch, "subagent", "running", "", json!({"title":"Names second pass (Opus)"}));
    l.item(&launch, "assistant_message", "completed", "Merged the corrected Fish licence. Waiting on the pricing revision and the names second pass.", json!({}));
    l.end_run(&launch, "completed");
    let landing = l.delegate("Heimdall landing page prototype").await;
    l.item(&landing, "command_execution", "completed", "$ npm run build\nok", json!({}));
    l.pass().await;
    l.pass().await;
    assert!(l.deliveries().is_empty(), "{:?}", l.deliveries());
    // Heimdall is off from here.
    l.new_run(&launch);
    l.item(&launch, "notification", "completed", "Subagent \"Pricing research\" finished", json!({}));
    l.item(&launch, "assistant_message", "completed", "Pricing is done. The names second pass is still running.", json!({}));
    l.end_run(&launch, "completed");
    l.set_item(&launch, &second, "completed");
    l.new_run(&launch);
    l.item(&launch, "notification", "completed", "Subagent \"Names second pass (Opus)\" finished", json!({}));
    l.item(&launch, "assistant_message", "completed", "I wrote the four files: competitors, pricing, voice and names.", json!({}));
    l.end_run(&launch, "completed");
    let review = l.item(&landing, "subagent", "running", "", json!({"title":"Independent design review of Heimdall page"}));
    l.item(&landing, "assistant_message", "completed", "Spawned the reviewer; waiting on it.", json!({}));
    l.end_run(&landing, "completed");
    l.set_item(&landing, &review, "completed");
    l.new_run(&landing);
    l.item(&landing, "notification", "completed", "Subagent \"Independent design review of Heimdall page\" finished", json!({}));
    l.item(&landing, "assistant_message", "completed", "Fixed the reviewer's findings; the page is at lab/landing/index.html.", json!({}));
    l.end_run(&landing, "completed");
    l.restart();
    for _ in 0..3 {
        l.pass().await;
    }
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    let text = |thread: &str| got.iter().find(|(id, _)| id.starts_with(&format!("terminal:{thread}:"))).map(|(_, t)| t.clone()).unwrap_or_default();
    // The turns that ended while Heimdall was off ride before each result, in order.
    assert!(
        text(&launch).contains("Final reply:\n\nEarlier turn:\nMerged the corrected Fish licence. Waiting on the pricing revision and the names second pass.\n\nEarlier turn:\nPricing is done. The names second pass is still running.\n\nLast turn:\nI wrote the four files"),
        "{}",
        text(&launch)
    );
    assert!(text(&landing).contains("Final reply:\n\nEarlier turn:\nSpawned the reviewer; waiting on it.\n\nLast turn:\nFixed the reviewer's findings"), "{}", text(&landing));
    assert!(got.iter().any(|(id, _)| *id == format!("terminal:{launch}:run:{launch}:3:completed")), "{got:?}");
    assert!(got.iter().any(|(id, _)| *id == format!("terminal:{landing}:run:{landing}:2:completed")), "{got:?}");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 2);
}

/// Worst case of the wait for a queued run to show what started it: it never starts and shows nothing. After the
/// grace the earlier turn counts as answered before a message (the rule before 21 Oct), so nothing is held for good.
#[tokio::test]
async fn a_queued_run_that_never_shows_its_start_holds_nothing_past_the_grace() {
    let l = Lab::new().await;
    let task = l.delegate("Engines").await;
    l.pass().await;
    l.item(&task, "assistant_message", "completed", "Speeds: Splash 94 tok/s.", json!({}));
    l.w.set_hold_timing(45_000, 60 * 60 * 1000);
    let first = format!("run:{task}:1");
    l.queue_run(&task);
    l.set_run(&task, &first, "completed");
    l.pass().await;
    assert!(l.deliveries().is_empty(), "within the grace: {:?}", l.deliveries());
    l.w.set_hold_timing(0, 60 * 60 * 1000);
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("terminal:{task}:{first}:completed"));
}

/// Review 21 Oct (night 2, item 3): holding back a progress turn must never lose what it said. The turn that read two
/// of three sub-agents carried their results ("Two of three back: A…, B…; waiting on C"); T3's turn after the third
/// says only "All done". One notice brings every withheld turn's reply, in order, then the last one.
#[tokio::test]
async fn a_withheld_turns_results_ride_in_the_next_notice_in_order() {
    let l = Lab::new().await;
    let task = l.delegate("Engine sweep").await;
    let [a, b, c] = ["Splash", "oMLX", "vllm-metal"].map(|t| l.item(&task, "subagent", "running", "", json!({"title":t})));
    l.item(&task, "assistant_message", "completed", "Three engine workers launched.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    // A and B finish; T3's turn reads them and waits on C.
    l.set_item(&task, &a, "completed");
    l.set_item(&task, &b, "completed");
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Subagent \"Splash\" and subagent \"oMLX\" finished", json!({}));
    l.item(&task, "assistant_message", "completed", "Two of three back: Splash 94 tok/s, oMLX 71 tok/s; waiting on vllm-metal.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    assert!(l.deliveries().is_empty(), "{:?}", l.deliveries());
    // C finishes; T3's turn says only that it is done.
    l.set_item(&task, &c, "completed");
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Subagent \"vllm-metal\" finished", json!({}));
    l.item(&task, "assistant_message", "completed", "All done: vllm-metal 40 tok/s.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("terminal:{task}:run:{task}:3:completed"));
    assert!(
        got[0].1.contains(
            "completed. Final reply:\n\nEarlier turn:\nThree engine workers launched.\n\nEarlier turn:\nTwo of three back: Splash 94 tok/s, oMLX 71 tok/s; waiting on vllm-metal.\n\nLast turn:\nAll done: vllm-metal 40 tok/s."
        ),
        "{}",
        got[0].1
    );
    // Carried once: the task's next turn brings only its own reply.
    l.call("t3_thread_send", json!({"threadId":task,"message":"Memory too?"})).await.unwrap();
    l.item(&task, "assistant_message", "completed", "Splash 18 GB.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[1].1.contains("Final reply:\n\nSplash 18 GB."), "{}", got[1].1);
}

/// Review 21 Oct: a run queued behind a finished turn is T3's own only when its first input is T3's hand-over of
/// child work, by the installed T3's own strings. A model switch puts a handoff item before the queued message; pull
/// request watches and commands wake with notifications of their own. Those are messages: the earlier turn is the
/// result at once. A delegated task's report is a hand-over: the earlier turn rides in the next notice.
#[tokio::test]
async fn only_t3s_hand_over_of_child_work_supersedes_a_turn() {
    // (case, the queued run's first items as (type, text), whether T3 hands over child work)
    type Starts = &'static [(&'static str, &'static str)];
    let cases: [(&str, Starts, bool); 5] = [
        ("model switch", &[("handoff", "Provider handoff"), ("user_message", "Then compare memory use.")], false),
        ("pull request", &[("notification", "#42: checks passed")], false),
        ("command", &[("notification", "Command \"cargo test\" (exit 0) finished")], false),
        ("delegated task", &[("notification", "Delegated task \"Benchmark\" finished")], true),
        ("sub-agents counted", &[("notification", "4 subagents finished")], true),
    ];
    for (case, starts, own) in cases {
        let l = Lab::new().await;
        l.w.set_hold_timing(45_000, 60 * 60 * 1000);
        let task = l.delegate("Engines").await;
        l.pass().await;
        let first = format!("run:{task}:1");
        l.item(&task, "assistant_message", "completed", "Speeds: Splash 94 tok/s.", json!({}));
        let next = l.queue_run(&task);
        l.set_run(&task, &first, "completed");
        for (kind, text) in starts {
            l.item_in(&task, &next, kind, "completed", text, json!({}));
        }
        l.set_run(&task, &next, "running");
        l.pass().await;
        let got = l.deliveries();
        if own {
            assert!(got.is_empty(), "{case}: {got:?}");
        } else {
            assert_eq!(got.len(), 1, "{case}: {got:?}");
            assert_eq!(got[0].0, format!("terminal:{task}:{first}:completed"), "{case}");
            assert!(got[0].1.contains("Final reply:\n\nSpeeds: Splash 94 tok/s."), "{case}: {}", got[0].1);
        }
        l.item_in(&task, &next, "assistant_message", "completed", "Memory: Splash 18 GB.", json!({}));
        l.set_run(&task, &next, "completed");
        l.pass().await;
        l.pass().await;
        let got = l.deliveries();
        let last = got.last().map(|(_, t)| t.as_str()).unwrap_or_default();
        if own {
            assert_eq!(got.len(), 1, "{case}: {got:?}");
            assert!(last.contains("Final reply:\n\nEarlier turn:\nSpeeds: Splash 94 tok/s.\n\nLast turn:\nMemory: Splash 18 GB."), "{case}: {last}");
        } else {
            assert_eq!(got.len(), 2, "{case}: {got:?}");
            assert!(last.contains("Final reply:\n\nMemory: Splash 18 GB."), "{case}: {last}");
        }
    }
}

/// Bug note 2026-11-03T23-16-29: the Arsenal site task (mcp:1fc57965) was found archived with its re-colour dead.
/// Archiving a thread ends its Claude session and every process it started, so Heimdall never archives a cleared task
/// while its work still runs, even after its result went out: a background command whose output is still written, a
/// command nothing can check (no output file) within `UNCHECKED_HOLD_MS`, or a Monitor within its timeout. Once that
/// work ends, the cleared task is archived as before.
#[tokio::test]
async fn a_cleared_task_with_live_background_work_or_a_monitor_is_never_archived() {
    let l = Lab::new().await;
    l.w.set_hold_timing(0, 0);
    let monitor = |id: &str| format!(
        "{{\n  \"toolName\": \"Monitor\",\n  \"input\": {},\n  \"output\": {}\n}}",
        json!({"description":"loco chain: failures, milestones","timeout_ms":1800000,"command":"tail -f out/loco7.log"}),
        json!({"taskId":id,"timeoutMs":1800000,"persistent":false})
    );
    let mut colour = Background::start(l.dir.path(), "bmc32z24v");
    let live = l.delegate("Arsenal site").await;
    // As it was started: a 1,900-character heredoc before the command, so T3's page of 1,500 characters per item cuts
    // the "Command running in background" line off.
    let heredoc = format!("cd lab/showcases && python3 - <<'EOF'\n{}EOF\nnice -n 10 python3 -u loco.py > out/loco7.log 2>&1", "s=s.replace(\"\"\"def step_colour(smooth):\"\"\", \"\"\"def step_colour(smooth, size=512):\"\"\")\n".repeat(25));
    assert!(heredoc.len() > 1600);
    l.item(&live, "command_execution", "completed", &colour.item(&heredoc, "bmc32z24v"), json!({}));
    let unchecked = l.delegate("Voice render").await;
    l.item(&unchecked, "command_execution", "completed", "$ python3 render.py\nCommand running in background with ID: bun1. Output …", json!({}));
    let watched = l.delegate("Model download").await;
    l.item(&watched, "dynamic_tool", "completed", &monitor("bmon1"), json!({}));
    for t in [&live, &unchecked, &watched] {
        l.item(t, "assistant_message", "completed", "Started; it runs in the background.", json!({}));
        l.end_run(t, "completed");
    }
    l.pass().await;
    l.pass().await;
    // Each result went out (the hold is over), and Toby cleared each island.
    assert_eq!(l.deliveries().len(), 3, "{:?}", l.deliveries());
    for t in [&live, &unchecked, &watched] {
        assert!(l.w.clear_task(t).unwrap());
    }
    assert!(l.w.archive_cleared().await.unwrap().is_empty());
    l.pass().await;
    assert!(l.calls("t3_thread_organize").is_empty(), "live work: never archived: {:?}", l.calls("t3_thread_organize"));
    assert!(l.calls("t3_thread_interrupt").is_empty());
    assert_eq!(l.w.background_work(&live).unwrap(), 1, "the island reads it as background work");
    // The re-colour ends (nothing writes its output), the command reports, the monitor stops: each is archived.
    colour.finish();
    for (t, text) in [(&unchecked, "Command \"python3 render.py\" finished"), (&watched, "Monitor \"loco chain: failures, milestones\" was stopped")] {
        l.new_run(t);
        l.item(t, "notification", "completed", text, json!({}));
        l.item(t, "assistant_message", "completed", "Done.", json!({}));
        l.end_run(t, "completed");
    }
    l.pass().await;
    l.pass().await;
    let _ = l.w.archive_cleared().await.unwrap();
    let archived: Vec<Value> = l.calls("t3_thread_organize").into_iter().map(|a| a["threadId"].clone()).collect();
    for t in [&live, &unchecked, &watched] {
        assert!(archived.contains(&json!(t)), "{t} archived once its work ended: {archived:?}");
    }
}

/// Fresh review, 4 Nov, of the read-on of cut command items (bug note 2026-11-03T23-16-29): a long foreground output
/// that quotes a background command's line (a grep of an old transcript) is no background command, so its cleared task
/// is archived as before and its island shows nothing in the background.
#[tokio::test]
async fn a_long_output_quoting_the_background_line_is_no_background_command() {
    let l = Lab::new().await;
    l.w.set_self_close(false); // lane S: this rule is about a finished task that stays open (task_status, a later turn, a cleared island)
    l.w.set_hold_timing(0, 0);
    let task = l.delegate("Transcript search").await;
    l.item(&task, "command_execution", "completed", "$ grep logs\nold: Command running in background with ID: stale1. Output is being written to: /tmp/stale1.output.", json!({}));
    l.item(&task, "assistant_message", "completed", "Quoted result\nCommand running in background with ID: stale2. Output …", json!({}));
    let text = format!(
        "$ grep -rn 'running in background' transcripts/\n{}transcripts/old.jsonl:12: Command running in background with ID: bfake1. Output is being written to: /tmp/old/bfake1.output.\n{}",
        "transcripts/a.jsonl:1: nothing here\n".repeat(60),
        "transcripts/b.jsonl:3: more lines\n".repeat(20)
    );
    l.item(&task, "command_execution", "completed", &text, json!({}));
    l.item(&task, "assistant_message", "completed", "Found one old background line.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.w.background_work(&task).unwrap(), 0);
    assert!(l.w.clear_task(&task).unwrap());
    let _ = l.w.archive_cleared().await.unwrap();
    assert_eq!(l.calls("t3_thread_organize"), vec![json!({"threadId":task,"action":"archive"})]);
}

/// A background command as Claude runs it: its output file, held open by the command's processes until it ends.
struct Background {
    child: std::process::Child,
    path: String,
}
impl Background {
    fn start(dir: &std::path::Path, id: &str) -> Self {
        let path = dir.join(format!("{id}.output")).to_string_lossy().into_owned();
        let child = std::process::Command::new("/bin/sh").arg("-c").arg(format!("exec sleep 120 > '{path}' 2>&1")).spawn().unwrap();
        while !std::path::Path::new(&path).exists() {
            std::thread::sleep(Duration::from_millis(5));
        }
        Self { child, path }
    }
    /// The item T3 shows for it (installed T3 0.1.1, 21 Oct 00:57, thread mcp:3b0e9161, position 277).
    fn item(&self, command: &str, id: &str) -> String {
        format!("$ {command}\nCommand running in background with ID: {id}. Output is being written to: {}. You will be notified when it completes. To check interim output, use Read on that file path.", self.path)
    }
    fn finish(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
    /// Claude Code stopping it (its session restarted): the processes end and the output file ends "[killed]", as
    /// the latency bench's bn3yh7xwe.output did (18 Nov 14:47:05; the bench wrote to its own run.log, so that line was
    /// all the file held).
    fn killed(&mut self) {
        self.finish();
        use std::io::Write;
        std::fs::OpenOptions::new().append(true).open(&self.path).unwrap().write_all(b"\n[killed]").unwrap();
    }
}
impl Drop for Background {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The Library embed batch's command line as Claude ran it in the background (14 Dec), as literal data: never run.
/// Measurements before the supervisor, its exit echo, a report after.
const SUPERVISED_SHAPE: &str = r##"cd /tmp/Library; date; V0=$(du -sk content/index/lance/vectors.lance | cut -f1); D0=$(df -k / | tail -1 | awk '{print $4}'); S=$(sed -n '$=' lab/out/embed-batch.log); lab/supervise.sh embed-batch lab/out/embed-batch.log .venv/bin/python lab/embed_filler.py --max-seconds 5400; echo "exit=$?"; sed -n "$((S+1)),\$p" lab/out/embed-batch.log | grep -vE "^\s|Traceback|File " | tail -6; echo "batches: $(sed -n "$((S+1)),\$p" lab/out/embed-batch.log | grep -c 'embedded +')"; echo "pauses: $(sed -n "$((S+1)),\$p" lab/out/embed-batch.log | grep -c 'memory guard')"; cat content/index/state/filler.json; echo; V1=$(du -sk content/index/lance/vectors.lance | cut -f1); D1=$(df -k / | tail -1 | awk '{print $4}'); echo "vectors.lance grew $(( (V1-V0)/1024 )) MB; free disk changed $(( (D1-D0)/1024 )) MB"; sysctl vm.swapusage"##;

/// The Library embed batch (14 Dec) as Claude ran it under `lab/supervise.sh`, with its exit line and cwd footer: its
/// run reads running while the supervisor's shell writes Claude's output file, across a restart; a reader of the
/// file alone is no running job, and its end without an exit line proves no failure; failed once `exit=1` came,
/// kept across a restart and after the file is gone. A quoted copy of the line is no job, a replay of the item in a
/// later run adds nothing, and only the run whose own terminal notice went out reads reported.
#[tokio::test]
async fn a_supervised_job_reads_running_then_failed_for_its_own_run() {
    let mut l = Lab::new().await;
    l.w.set_self_close(false);
    let task = l.delegate("Library embed batch").await;
    let run1 = format!("run:{task}:1");
    let run2 = format!("run:{task}:2");
    let tasks = l.dir.path().join("tasks");
    std::fs::create_dir_all(&tasks).unwrap();
    let mut job = Background::start(&tasks, "bemb1");
    let root = l.dir.path().to_string_lossy().into_owned();
    let command = SUPERVISED_SHAPE.replace("/tmp/Library", &root);
    let footer = |id: &str, path: &str| {
        format!("Command running in background with ID: {id}. Output is being written to: {path}. You will be notified when it completes.\nSession cwd remains {root}; directory changes made by the backgrounded command do not apply to subsequent commands.")
    };
    let text = format!("$ {command}\n{}", footer("bemb1", &job.path));
    // The same line only quoted, by a search or by a backgrounded echo that still runs, is no job.
    l.item(&task, "command_execution", "completed", &format!("$ grep -n \"lab/supervise.sh\" notes.md\n{command}"), json!({}));
    let mut quote = Background::start(&tasks, "bquote");
    let quoted = format!("echo 'lab/supervise.sh embed-batch lab/out/embed-batch.log .venv/bin/python lab/embed_filler.py; echo \"exit=$?\"'; sleep 120");
    l.item(&task, "command_execution", "completed", &format!("$ {quoted}\n{}", footer("bquote", &quote.path)), json!({}));
    l.item(&task, "command_execution", "completed", &text, json!({}));
    l.item(&task, "assistant_message", "completed", "The embed batch runs under the supervisor.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.w.supervised_state(&task, &run1).unwrap(), Some("running"));
    assert_eq!(l.w.supervised_state(&task, &run2).unwrap(), None, "another run");
    assert_eq!(l.w.supervised_state("other", &run1).unwrap(), None, "another thread");
    assert!(!l.w.terminal_reported(&task, &run1).unwrap(), "held for its background work: {:?}", l.deliveries());
    l.restart_process();
    assert_eq!(l.w.supervised_state(&task, &run1).unwrap(), Some("running"), "after a restart, by the last probe");
    l.pass().await;
    assert_eq!(l.w.supervised_state(&task, &run1).unwrap(), Some("running"), "after a restart, probed again");
    // The supervisor's shell closes while something only reads the file: no writer, no exit line yet, no end proved.
    let mut reader = std::process::Command::new("/bin/sh").arg("-c").arg(format!("exec sleep 120 < '{}'", job.path)).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    job.finish();
    l.pass().await;
    assert_eq!(l.w.supervised_state(&task, &run1).unwrap(), None, "a reader is no writer, and a missing exit line is no failure");
    // Its echo's exit=1, as the shell writes it.
    {
        use std::io::Write;
        std::fs::OpenOptions::new().append(true).open(&job.path).unwrap().write_all(b"exit=1\n").unwrap();
    }
    assert_eq!(l.w.supervised_state(&task, &run1).unwrap(), Some("failed"), "the quoted echo still runs and is not counted");
    let _ = reader.kill();
    let _ = reader.wait();
    quote.finish();
    l.restart_process();
    assert_eq!(l.w.supervised_state(&task, &run1).unwrap(), Some("failed"), "after a restart");
    // T3 hands the command's end to the next run, whose own result is reported; a replay of the job's item there
    // adds no job to it.
    l.new_run(&task);
    l.item(&task, "command_execution", "completed", &text, json!({}));
    l.item(&task, "notification", "completed", "Command \"Library embed batch\" finished", json!({}));
    l.item(&task, "assistant_message", "completed", "The embed batch failed: exit 1.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert!(got.iter().any(|(id, _)| *id == format!("terminal:{task}:{run2}:completed")), "{got:?}");
    assert!(l.w.terminal_reported(&task, &run2).unwrap());
    assert_eq!(l.w.supervised_state(&task, &run2).unwrap(), None, "the reporting run started no job");
    assert_eq!(l.w.supervised_state(&task, &run1).unwrap(), Some("failed"), "the replay reset nothing");
    std::fs::remove_file(&job.path).unwrap();
    assert_eq!(l.w.supervised_state(&task, &run1).unwrap(), Some("failed"), "kept once proved, with the file gone");
}

/// Review: the passes never settle an archived thread's record, so its old output files would count as running for
/// good by existing. Its job island's count probes them instead: only a process writing an output file counts (a
/// reader is no job), its supervised job is probed in the same call, and nothing in the record is closed by it.
#[tokio::test]
async fn an_archived_threads_work_counts_only_what_still_writes() {
    let l = Lab::new().await;
    l.w.set_self_close(false);
    let task = l.delegate("Library embed batch").await;
    let run1 = format!("run:{task}:1");
    let tasks = l.dir.path().join("tasks");
    std::fs::create_dir_all(&tasks).unwrap();
    let mut job = Background::start(&tasks, "barc1");
    let mut plain = Background::start(&tasks, "barc2");
    let root = l.dir.path().to_string_lossy().into_owned();
    let command = SUPERVISED_SHAPE.replace("/tmp/Library", &root);
    l.item(&task, "command_execution", "completed", &format!("$ {command}\nCommand running in background with ID: barc1. Output is being written to: {}. You will be notified when it completes.\nSession cwd remains {root}; directory changes made by the backgrounded command do not apply to subsequent commands.", job.path), json!({}));
    l.item(&task, "command_execution", "completed", &plain.item("sleep 120", "barc2"), json!({}));
    l.item(&task, "assistant_message", "completed", "Both run in the background.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.w.archived_background_work(&task).await.unwrap(), 2, "both written");
    assert_eq!(l.w.supervised_state(&task, &run1).unwrap(), Some("running"));
    // The plain command ends while something only reads its file: no writer, no job, though the file is there.
    let mut reader = std::process::Command::new("/bin/sh").arg("-c").arg(format!("exec sleep 120 < '{}'", plain.path)).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    plain.finish();
    assert_eq!(l.w.archived_background_work(&task).await.unwrap(), 1, "a reader is no writer");
    assert!(l.w.background_work(&task).unwrap() >= 2, "the record itself is left as it was");
    // The supervised job prints its exit line and ends: nothing of the thread runs, and its end is read.
    {
        use std::io::Write;
        std::fs::OpenOptions::new().append(true).open(&job.path).unwrap().write_all(b"exit=0\n").unwrap();
    }
    job.finish();
    assert_eq!(l.w.archived_background_work(&task).await.unwrap(), 0);
    assert_eq!(l.w.supervised_state(&task, &run1).unwrap(), Some("done"));
    let _ = reader.kill();
    let _ = reader.wait();
}

/// Bug note 2026-10-21T01-28-46, replayed from the TTS research task (mcp:3b0e9161): its final reply came at 01:07
/// and woke nothing until 01:29. Four background downloads were still counted open: two finished while a later turn
/// ran (T3 writes no item for that), and the two "finished" notifications T3 did write quote the command's
/// description ("Wait for Maya1 download"), not its command line, so nothing matched and the reply waited out the
/// 30-minute hold. Now a finished turn's background commands count only while something writes their output file.
#[tokio::test]
async fn a_final_reply_is_not_held_by_background_commands_that_finished_unseen() {
    let l = Lab::new().await;
    l.w.set_self_close(false); // lane S: this rule is about a finished task that stays open (task_status, a later turn, a cleared island)
    let task = l.delegate("Research: small high-quality TTS for Heimdall").await;
    let mut chatterbox = Background::start(l.dir.path(), "b0a5nzni8");
    let mut voxcpm = Background::start(l.dir.path(), "bvt6app9s");
    let cmd = |m: &str| format!("until grep -qE \"^(OK|FAIL)\" fetch-{m}.log; do sleep 15; done; cat fetch-{m}.log | grep -E \"^(OK|FAIL)\" | cut -c1-80");
    l.item(&task, "command_execution", "completed", &chatterbox.item(&cmd("mlx-community_chatterbox-turbo-fp16"), "b0a5nzni8"), json!({}));
    l.item(&task, "command_execution", "completed", &voxcpm.item(&cmd("mlx-community_VoxCPM2-bf16"), "bvt6app9s"), json!({}));
    l.item(&task, "assistant_message", "completed", "Downloads are still running; I'll render each model as it lands and then build the page.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    assert!(l.deliveries().is_empty(), "both downloads still run: {:?}", l.deliveries());
    assert!(l.call("task_status", json!({})).await.unwrap().contains("waiting on 2 background commands"));
    // Another command's notification starts turn 2 (its description, matching nothing). Both downloads finish while
    // it runs: no item. It starts the Maya1 wait in the background and ends.
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Command \"Install UTMOS naturalness predictor in separate venv\" finished", json!({}));
    chatterbox.finish();
    voxcpm.finish();
    let mut maya = Background::start(l.dir.path(), "byy7tyfva");
    l.item(&task, "command_execution", "completed", &maya.item(&cmd("maya-research_maya1"), "byy7tyfva"), json!({}));
    l.item(&task, "assistant_message", "completed", "Waiting for the last three downloads (Maya1, VibeVoice, Kyutai); I'll render them and finish the page when they land.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert!(l.deliveries().is_empty(), "the Maya1 wait still runs: {:?}", l.deliveries());
    assert!(l.call("task_status", json!({})).await.unwrap().contains("waiting on 1 background command"), "the finished downloads no longer count");
    // The Maya1 wait finishes while idle: T3 starts turn 3 with its description; turn 3 has the result.
    maya.finish();
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Command \"Wait for Maya1 download\" finished", json!({}));
    l.item(&task, "assistant_message", "completed", "1. I can't listen to audio, so these are my best guesses. Page with all 11 models: compare.html", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("terminal:{task}:run:{task}:3:completed"));
    assert!(got[0].1.contains("Last turn:\n1. I can't listen to audio") && !got[0].1.contains("still has background work"), "{}", got[0].1);
    assert!(l.call("task_status", json!({})).await.unwrap().contains("· done ·"));
}

/// Bug note 2026-10-22T22-19-38, replayed from task mcp:6b581c50 ("Install planned voice pipeline"): the worker ended a
/// turn after each benchmark shard ("Shard 3 of 8 is running"), and every turn woke Heimdall with a "completed" notice
/// naming the same background commands, including a check run and a commit that had ended long before (only commands
/// within `BACKGROUND_HOLD_MS` were probed). Now finished commands of any age are settled, one notice names the work
/// still running, the shard turns after it wake nothing, and the final result carries their replies. The withholding
/// ends `SUBAGENT_HOLD_MS` after that notice.
#[tokio::test]
async fn shard_turns_waiting_on_background_work_already_reported_wake_nothing() {
    let l = Lab::new().await;
    // Every background command is past its hold at once.
    l.w.set_hold_timing(0, 0);
    let task = l.delegate("Install planned voice pipeline").await;
    let mut check = Background::start(l.dir.path(), "bijwaztup");
    let mut bench = Background::start(l.dir.path(), "bl7nqie41");
    l.item(&task, "command_execution", "completed", &check.item("CARGO_BUILD_JOBS=2 CC=/usr/bin/clang nice -n 19 scripts/check.sh > /tmp/heimdall-voice-install-check.log 2>&1", "bijwaztup"), json!({}));
    check.finish();
    l.item(&task, "command_execution", "completed", &bench.item("OUT=lab/eval/data/screen-bench && python3 lab/eval/bench.py --shards 8", "bl7nqie41"), json!({}));
    l.item(&task, "assistant_message", "completed", "Installed. The benchmark runs in 8 shards; shard 1 of 8 is running.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].1.contains("It still has background work running: OUT=lab/eval/data/screen-bench") && !got[0].1.contains("check.sh"), "{}", got[0].1);
    // Shards 2-5: each turn ends with only the reported benchmark running.
    for shard in 2..=5 {
        l.new_run(&task);
        l.item(&task, "notification", "completed", &format!("Command \"Wait for shard {}\" finished", shard - 1), json!({}));
        l.item(&task, "assistant_message", "completed", &format!("Shard {shard} of 8 is running."), json!({}));
        l.end_run(&task, "completed");
        l.pass().await;
        l.pass().await;
        assert_eq!(l.deliveries().len(), 1, "shard {shard}: {:?}", l.deliveries());
    }
    // The benchmark ends; the next turn has the result, with the shard turns' replies before it.
    bench.finish();
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Command \"Run the voice benchmark\" finished", json!({}));
    l.item(&task, "assistant_message", "completed", "All 8 shards done: the planned pipeline wins on every screen.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[1].0, format!("terminal:{task}:run:{task}:6:completed"));
    let shards = (2..=5).map(|k| format!("Earlier turn:\nShard {k} of 8 is running.\n\n")).collect::<String>();
    assert!(got[1].1.contains(&format!("Final reply:\n\n{shards}Last turn:\nAll 8 shards done")) && !got[1].1.contains("background work"), "{}", got[1].1);

    // A turn a message started is an answer and goes out; past `SUBAGENT_HOLD_MS` after the notice, a turn waiting
    // on the same work goes out too.
    let task = l.delegate("Long soak").await;
    let soak = Background::start(l.dir.path(), "bsoak1");
    l.item(&task, "command_execution", "completed", &soak.item("scripts/soak.sh", "bsoak1"), json!({}));
    l.item(&task, "assistant_message", "completed", "Soak started.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 3, "{:?}", l.deliveries());
    l.new_run(&task);
    l.item(&task, "user_message", "completed", "How is it going?", json!({}));
    l.item(&task, "assistant_message", "completed", "Soak at hour 2, no errors.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 4, "{got:?}");
    assert!(got[3].1.contains("Final reply:\n\nSoak at hour 2"), "{}", got[3].1);
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Command \"Check the soak log\" finished", json!({}));
    l.item(&task, "assistant_message", "completed", "Soak at hour 3, no errors.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 4, "{:?}", l.deliveries());
    l.w.set_subagent_hold(0);
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 5, "{got:?}");
    assert!(got[4].1.contains("It still has background work running: scripts/soak.sh") && got[4].1.contains("Final reply:\n\nSoak at hour 3"), "{}", got[4].1);

    // Review 23 Oct: a turn T3 started to hand over finished sub-agents is news, even with the reported work running.
    l.w.set_subagent_hold(30 * 60 * 1000);
    l.new_run(&task);
    l.item(&task, "notification", "completed", "4 subagents finished", json!({}));
    l.item(&task, "assistant_message", "completed", "All four reviews are in: ship it.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 6, "{got:?}");
    assert!(got[5].1.contains("All four reviews are in"), "{}", got[5].1);
}

/// Bug notes 2026-10-24T20-06-04 and 2026-10-25T21-22-04, replayed from tasks mcp:dffaf13e ("Decider v4: master
/// dataset") and mcp:b2d9d14a ("Drama 3 BF16 download"): each worker armed a Claude Monitor on its own background job,
/// and every event the monitor printed started a turn with T3's "Background activity updated" ("Labelling is at 121
/// of 318", "Shard 4 of 16 is done"). That start counted as T3 handing over finished sub-agents, which is news, and
/// the Monitor was not counted as background work at all, so each tick woke Heimdall. Now a Monitor is background work
/// until its stop, a TaskStop or its own timeout; once a notice has named the work, the event turns ride in the next
/// notice; a re-armed monitor over the same work is not news; and the turn after the job's "finished" is the result
/// even while the monitor still runs.
#[tokio::test]
async fn monitor_event_turns_over_reported_background_work_wake_nothing() {
    let l = Lab::new().await;
    l.w.set_hold_timing(0, 0);
    let task = l.delegate("Drama 3 BF16 download").await;
    let mut download = Background::start(l.dir.path(), "bxuaynr0t");
    l.item(&task, "command_execution", "completed", &download.item("nice -n 19 python3 -I fetch.py >> fetch.log 2>&1", "bxuaynr0t"), json!({}));
    let monitor = |id: &str, what: &str| {
        // A long command line: the task id comes after the page's 1,500 characters per item.
        let command = format!("LOG=fetch.log; n=0; while true; do {} sleep 20; done", "t=$(wc -l < \"$LOG\"); ".repeat(60));
        // T3 writes the tool name first (installed T3, mcp:b2d9d14a position 27).
        format!(
            "{{\n  \"toolName\": \"Monitor\",\n  \"input\": {},\n  \"output\": {}\n}}",
            json!({"description":what,"timeout_ms":1800000,"command":command}),
            json!({"taskId":id,"timeoutMs":1800000,"persistent":false})
        )
    };
    l.item(&task, "dynamic_tool", "completed", &monitor("bi2qmljy0", "Drama BF16 download progress, retries, failures and completion"), json!({}));
    l.item(&task, "assistant_message", "completed", "The download is running; I'm waiting on the progress monitor.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].1.contains("monitor \"Drama BF16 download progress, retries, failures and completion\"") && got[0].1.contains("fetch.py"), "{}", got[0].1);
    // Shard events: each a turn T3 starts with "Background activity updated".
    for shard in 1..=3 {
        l.new_run(&task);
        l.item(&task, "notification", "completed", "Background activity updated", json!({}));
        l.item(&task, "assistant_message", "completed", &format!("Shard {shard} of 16 is done; still downloading."), json!({}));
        l.end_run(&task, "completed");
        l.pass().await;
        l.pass().await;
        assert_eq!(l.deliveries().len(), 1, "shard {shard}: {:?}", l.deliveries());
    }
    // The monitor times out and is re-armed with the same description: still progress.
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Monitor \"Drama BF16 download progress, retries, failures and completion\" was stopped", json!({}));
    l.item(&task, "dynamic_tool", "completed", &monitor("b7a7rlvzd", "Drama BF16 download progress, retries, failures and completion"), json!({}));
    l.item(&task, "assistant_message", "completed", "The monitor expired; re-armed for the final exit only.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "re-arm: {:?}", l.deliveries());
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Background activity updated", json!({}));
    l.item(&task, "assistant_message", "completed", "Shard 12 of 16 is done.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "after the re-arm: {:?}", l.deliveries());
    // The download finishes; the monitor still runs. That turn is the result, with the progress before it.
    download.finish();
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Command \"Resume BF16 download from partial blobs\" finished", json!({}));
    l.item(&task, "assistant_message", "completed", "The full-precision Drama 3 is downloaded and verified.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[1].1.contains("Earlier turn:\nShard 1 of 16 is done") && got[1].1.contains("Last turn:\nThe full-precision Drama 3 is downloaded"), "{}", got[1].1);

    // A Monitor alone (mcp:dffaf13e: its runners' commands had ended): named once, then its ticks wake nothing, until
    // a TaskStop ends it; a sub-agent's result handed over by "Background activity updated" is news.
    let task = l.delegate("Decider v4: master dataset").await;
    l.item(&task, "dynamic_tool", "completed", &monitor("bmon1", "labelling stages complete or error"), json!({}));
    l.item(&task, "assistant_message", "completed", "Labelling is at 95 of 318; the monitor reports each stage.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 3, "{:?}", l.deliveries());
    for n in [108, 121, 135] {
        l.new_run(&task);
        l.item(&task, "notification", "completed", "Background activity updated", json!({}));
        l.item(&task, "assistant_message", "completed", &format!("Labelling is at {n} of 318. Still waiting."), json!({}));
        l.end_run(&task, "completed");
        l.pass().await;
        l.pass().await;
        assert_eq!(l.deliveries().len(), 3, "{n}: {:?}", l.deliveries());
    }
    let reviewer = l.item(&task, "subagent", "running", "", json!({"title":"Review the rubric"}));
    l.pass().await;
    l.set_item(&task, &reviewer, "completed");
    l.pass().await;
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Background activity updated", json!({}));
    l.item(&task, "assistant_message", "completed", "The rubric review is back: two fixes.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 4, "{got:?}");
    assert!(got[3].1.contains("The rubric review is back"), "{}", got[3].1);
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Background activity updated", json!({}));
    l.item(&task, "dynamic_tool", "completed", "{\n  \"toolName\": \"TaskStop\",\n  \"input\": {\"task_id\": \"bmon1\"}\n}", json!({}));
    l.item(&task, "assistant_message", "completed", "All 318 labelled; dataset written.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 5, "{got:?}");
    assert!(got[4].1.contains("All 318 labelled") && !got[4].1.contains("background work"), "{}", got[4].1);
}

/// Review 27 Oct of the Monitor rule: a different watch is news once; a background command that finishes and reports
/// through "Background activity updated" while a monitor runs is the result; a mixed "Monitor … and command …"
/// notification closes both; a Monitor item still starting (no task id yet) is tracked once it has one.
#[tokio::test]
async fn monitor_rule_edges() {
    let l = Lab::new().await;
    l.w.set_self_close(false); // lane S: this rule is about a finished task that stays open (task_status, a later turn, a cleared island)
    l.w.set_hold_timing(0, 0);
    let monitor = |id: Option<&str>, what: &str| {
        let output = id.map_or(String::new(), |id| format!(",\n  \"output\": {}", json!({"taskId":id,"timeoutMs":1800000,"persistent":false})));
        format!("{{\n  \"toolName\": \"Monitor\",\n  \"input\": {}{output}\n}}", json!({"description":what,"timeout_ms":1800000,"command":"tail -f run.log"}))
    };
    let task = l.delegate("Train the decider").await;
    let mut train = Background::start(l.dir.path(), "btrain1");
    l.item(&task, "command_execution", "completed", &train.item("python3 train.py", "btrain1"), json!({}));
    // The monitor item while it starts: no task id yet.
    let m = l.item(&task, "dynamic_tool", "running", &monitor(None, "training loss and errors"), json!({}));
    l.pass().await;
    l.with(&task, |t| {
        for i in t["items"].as_array_mut().unwrap().iter_mut().filter(|i| i["itemId"] == m) {
            i["status"] = json!("completed");
            i["text"] = json!(monitor(Some("bmonA"), "training loss and errors"));
        }
    });
    l.item(&task, "assistant_message", "completed", "Training runs; the monitor reports the loss.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].1.contains("monitor \"training loss and errors\""), "a monitor read before its id is still tracked: {}", got[0].1);
    // A different watch is news once.
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Background activity updated", json!({}));
    l.item(&task, "dynamic_tool", "completed", &monitor(Some("bmonB"), "GPU memory"), json!({}));
    l.item(&task, "assistant_message", "completed", "Step 200: loss 0.52. Watching GPU memory too.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 2, "{:?}", l.deliveries());
    // Ticks after that wake nothing.
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Background activity updated", json!({}));
    l.item(&task, "assistant_message", "completed", "Step 400: loss 0.47.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 2, "{:?}", l.deliveries());
    // The training command ends unseen; its end reaches the next turn as "Background activity updated": the result.
    train.finish();
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Background activity updated", json!({}));
    l.item(&task, "assistant_message", "completed", "Training finished: loss 0.31, checkpoint saved.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got[2].1.contains("Training finished"), "{}", got[2].1);
    // A mixed notification closes the monitor and the command it names.
    let task = l.delegate("Fetch the weights").await;
    let fetch = Background::start(l.dir.path(), "bfetch1");
    l.item(&task, "command_execution", "completed", &fetch.item("python3 fetch.py", "bfetch1"), json!({}));
    l.item(&task, "dynamic_tool", "completed", &monitor(Some("bmonC"), "fetch progress"), json!({}));
    l.item(&task, "assistant_message", "completed", "Fetching.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 4, "{:?}", l.deliveries());
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Monitor \"fetch progress\" and command \"python3 fetch.py\" finished", json!({}));
    l.item(&task, "assistant_message", "completed", "All weights fetched.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 5, "{got:?}");
    assert!(got[4].1.contains("All weights fetched") && !got[4].1.contains("background work"), "{}", got[4].1);
    drop(fetch);
    // A Monitor item T3 left open without its task id (its turn over) never stops the reading of what follows.
    let task = l.delegate("Stuck monitor").await;
    l.item(&task, "dynamic_tool", "running", &monitor(None, "never started"), json!({}));
    l.item(&task, "assistant_message", "completed", "The turn was interrupted.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.new_run(&task);
    l.item(&task, "user_message", "completed", "Start the soak.", json!({}));
    let soak = Background::start(l.dir.path(), "bsoak9");
    l.item(&task, "command_execution", "completed", &soak.item("scripts/soak.sh", "bsoak9"), json!({}));
    l.item(&task, "assistant_message", "completed", "Soak started.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert!(got.last().is_some_and(|(_, t)| t.contains("Soak started") && t.contains("background work running: scripts/soak.sh")), "what follows the stuck item is tracked: {got:?}");
}

/// Bug note 2026-10-24T23-34-21, replayed from task mcp:14c20ff4 ("Decider v4: max-RAM training launcher"): from 23:34
/// its turns failed at once on "Failed to authenticate: OAuth session expired and could not be refreshed" and the task
/// was reported failed while its background work ran; a turn started at 23:40 worked. Now such a failure is retried
/// once by itself after `AUTH_RETRY_MS` and wakes nothing; a retry that works brings the result, one that fails again
/// is reported with what it means. Bug note 2026-10-24T23-42-04: meanwhile Heimdall's own sends to it are refused,
/// instead of stacking behind the same failure.
#[tokio::test]
async fn a_task_turn_failing_on_its_sign_in_is_retried_once_and_not_re_steered() {
    const AUTH: &str = "Failed to authenticate: OAuth session expired and could not be refreshed";
    let l = Lab::new().await;
    l.w.set_self_close(false); // lane S: this rule is about a finished task that stays open (task_status, a later turn, a cleared island)
    l.w.set_auth_retry(60 * 60 * 1000);
    let task = l.delegate("Decider v4: max-RAM training launcher").await;
    l.item(&task, "assistant_message", "completed", "Training launched; I'll check the first epoch.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    // T3's next turn fails on the sign-in at once, twice.
    for _ in 0..2 {
        l.new_run(&task);
        l.item(&task, "notification", "completed", "Background activity updated", json!({}));
        l.item(&task, "assistant_message", "completed", AUTH, json!({}));
        l.end_run(&task, "failed");
        l.pass().await;
    }
    assert_eq!(l.deliveries().len(), 1, "a sign-in failure wakes nothing: {:?}", l.deliveries());
    assert!(l.calls("t3_thread_send").is_empty());
    // Once it is due, the next pass sends the one retry; its turn works.
    l.w.set_auth_retry(0);
    l.pass().await;
    let sends = l.calls("t3_thread_send");
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert_eq!(sends[0]["message"], t3::workers::AUTH_RETRY_MESSAGE);
    l.pass().await;
    assert_eq!(l.calls("t3_thread_send").len(), 1, "one retry only");
    // While the retry turn works, Heimdall's own message goes through (review 27 Oct: it was refused).
    let steer = l.call("t3_thread_send", json!({"threadId":task,"message":"Also log the loss."})).await.unwrap();
    assert!(!steer.contains("NOT_SENT"), "{steer}");
    l.item(&task, "assistant_message", "completed", "Epoch 1 done: loss 0.41.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[1].1.contains("completed") && got[1].1.contains("Last turn:\nEpoch 1 done") && !got[1].1.contains("sign-in"), "{}", got[1].1);
    // The failed turns' own words ride before it: nothing is lost.
    assert!(got[1].1.contains(&format!("Earlier turn:\n{AUTH}")), "{}", got[1].1);

    // The retry fails the same way: reported, and Heimdall's own message is refused for the cooldown.
    l.new_run(&task);
    l.item(&task, "assistant_message", "completed", AUTH, json!({}));
    l.end_run(&task, "failed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 2, "{:?}", l.deliveries());
    l.item(&task, "assistant_message", "completed", AUTH, json!({}));
    l.end_run(&task, "failed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got[2].1.contains("failed") && got[2].1.contains("after Heimdall's one automatic retry") && got[2].1.contains("send it nothing until then"), "{}", got[2].1);
    let refused = l.call("t3_thread_send", json!({"threadId":task,"message":"Resume the training."})).await.unwrap_err().to_string();
    assert!(refused.starts_with("NOT_SENT:") && refused.contains("Send after"), "{refused}");
    assert_eq!(l.calls("t3_thread_send").len(), 3, "nothing more went out");

    // A failure whose own first line is no sign-in error is reported at once, whatever else it quotes.
    let crash = l.delegate("Upload the dataset").await;
    l.item(&crash, "assistant_message", "completed", "The upload script crashed.\nIts log says: 401 Unauthorized from the HF API.", json!({}));
    l.end_run(&crash, "failed");
    l.pass().await;
    assert!(l.deliveries().last().is_some_and(|(id, text)| id.ends_with(":failed") && text.contains("The upload script crashed")), "{:?}", l.deliveries());
    let delivered = l.deliveries().len();

    // A task that works again by itself before the retry is due gets no retry (review 27 Oct).
    l.w.set_auth_retry(60 * 60 * 1000);
    let back = l.delegate("Night labelling").await;
    l.item(&back, "assistant_message", "completed", AUTH, json!({}));
    l.end_run(&back, "failed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), delivered);
    let sends = l.calls("t3_thread_send").len();
    l.new_run(&back);
    l.item(&back, "notification", "completed", "Command \"label.py\" finished", json!({}));
    l.item(&back, "assistant_message", "completed", "Labelling finished: 318 of 318.", json!({}));
    l.end_run(&back, "completed");
    l.w.set_auth_retry(0);
    l.pass().await;
    l.pass().await;
    assert_eq!(l.calls("t3_thread_send").len(), sends, "no retry to a task that recovered");
    assert!(l.deliveries().last().is_some_and(|(_, text)| text.contains("Labelling finished")), "{:?}", l.deliveries());
    let delivered = l.deliveries().len();

    // night1114 relay (bug note 2026-11-13T10-54-06): while the retry is still due, a send (Toby's restart, 10:48)
    // goes through and is that retry: no second, automatic one follows, and the answer says so.
    l.w.set_auth_retry(60 * 60 * 1000);
    let other = l.delegate("Drama 3 BF16 download").await;
    l.item(&other, "assistant_message", "completed", AUTH, json!({}));
    l.end_run(&other, "failed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), delivered, "{:?}", l.deliveries());
    let sent = l.call("t3_thread_send", json!({"threadId":other,"message":"Carry on."})).await.unwrap();
    assert!(!sent.contains("NOT_SENT") && sent.contains("this message is its retry"), "{sent}");
    let sends = l.calls("t3_thread_send").len();
    l.w.set_auth_retry(0);
    l.pass().await;
    l.pass().await;
    assert_eq!(l.calls("t3_thread_send").len(), sends, "the send was the retry: no automatic one after it");
    // Its turn (the run the send started) fails on its sign-in again: that is the retry failing, reported once; a send
    // right after is refused with when.
    l.item(&other, "assistant_message", "completed", AUTH, json!({}));
    l.end_run(&other, "failed");
    l.pass().await;
    assert!(l.deliveries().last().is_some_and(|(_, text)| text.contains("after Heimdall's one automatic retry")), "{:?}", l.deliveries());
    let refused = l.call("t3_thread_send", json!({"threadId":other,"message":"Carry on."})).await.unwrap_err().to_string();
    assert!(refused.contains("NOT_SENT") && refused.contains("Send after"), "{refused}");
    // Bounded (review 27 Oct): past the cooldown, a send goes through.
    l.w.set_auth_cooldown(0);
    let sent = l.call("t3_thread_send", json!({"threadId":other,"message":"Carry on."})).await.unwrap();
    assert!(!sent.contains("NOT_SENT"), "{sent}");
}

/// Bug note 2026-10-24T23-42-04 (Toby stopped a worker with about seven of Heimdall's messages piled on it): a send to
/// a thread where Heimdall's own earlier message still waits in T3's queue joins that message; one turn reads both.
#[tokio::test]
async fn heimdalls_sends_join_its_own_message_still_queued() {
    let l = Lab::new().await;
    let task = l.delegate("Decider v4: master dataset").await;
    let first = l.call("t3_thread_send", json!({"threadId":task,"message":"Switch the runners to effort high.","mode":"queue"})).await.unwrap();
    assert!(first.contains("Queued run"), "{first}");
    let joined = l.call("t3_thread_send", json!({"threadId":task,"message":"And stop reporting progress."})).await.unwrap();
    assert!(joined.starts_with("Added to your message still queued"), "{joined}");
    assert_eq!(l.calls("t3_thread_send").len(), 1, "no second turn");
    let queue = l.with(&task, |t| t["runs"].as_array().unwrap().iter().filter(|r| r["status"] == "queued").count());
    assert_eq!(queue, 1);
    let text = l.with(&task, |t| t["items"].as_array().unwrap().iter().rev().find(|i| i["type"] == "user_message").unwrap()["text"].clone());
    // One mark from Heimdall (bug note 2026-11-08T06-13-58), at the end after the words (14 Dec), not one per message.
    assert_eq!(text, format!("Switch the runners to effort high.\n\nAnd stop reporting progress.\n\n{}", t3::workers::steer_mark()));
    // The same operation replayed (a lost answer) joins nothing twice.
    let args = json!({"threadId":task,"message":"And keep the logs."});
    let once = l.w.execute("t3_thread_send", args.clone(), "op-join", &l.p()).await.unwrap();
    let again = l.w.execute("t3_thread_send", args, "op-join", &l.p()).await.unwrap();
    assert_eq!(once, again);
    let text = l.with(&task, |t| t["items"].as_array().unwrap().iter().rev().find(|i| i["type"] == "user_message").unwrap()["text"].clone());
    assert_eq!(text, format!("Switch the runners to effort high.\n\nAnd stop reporting progress.\n\nAnd keep the logs.\n\n{}", t3::workers::steer_mark()));
    // Heimdall stopped between T3's edit and recording it: the same message again finds itself joined already.
    let crashed = format!("Switch the runners to effort high.\n\nAnd stop reporting progress.\n\nAnd keep the logs.\n\nAnd tidy up.\n\n{}", t3::workers::steer_mark());
    let crashed = crashed.as_str();
    l.with(&task, |t| {
        let i = t["items"].as_array_mut().unwrap().iter_mut().rev().find(|i| i["type"] == "user_message").unwrap();
        i["text"] = json!(crashed);
    });
    let again = l.w.execute("t3_thread_send", json!({"threadId":task,"message":"And tidy up."}), "op-crash", &l.p()).await.unwrap();
    assert!(again.starts_with("Added"), "{again}");
    let text = l.with(&task, |t| t["items"].as_array().unwrap().iter().rev().find(|i| i["type"] == "user_message").unwrap()["text"].clone());
    assert_eq!(text, crashed);
    // Once that turn has started, a send is a send again (here a steer into it).
    let queued = l.with(&task, |t| t["runs"].as_array().unwrap().last().unwrap()["runId"].as_str().unwrap().to_owned());
    l.with(&task, |t| {
        for r in t["runs"].as_array_mut().unwrap().iter_mut() {
            if r["runId"] == queued { r["status"] = json!("running"); r["startedAt"] = json!(iso(0)); } else if r["status"] == "running" { r["status"] = json!("completed"); }
        }
    });
    let steer = l.call("t3_thread_send", json!({"threadId":task,"message":"Also write the README."})).await.unwrap();
    assert!(!steer.starts_with("Added"), "{steer}");
    assert_eq!(l.calls("t3_thread_send").len(), 2);
}

/// After a rebuild and restart the agent still follows every task and thread it followed, and
/// After a rebuild and restart the agent still follows every task and thread it followed, and
/// gets each completion once: one that came while Heimdall was down (at startup), one after the restart, and one
/// whose delivery the quit cut short (offered again under the same id, which the agent's deliveries deduplicate).
/// The agent also gets one short restart notice listing what it follows; a later agent start in the same process
/// (a model switch) sends none.
#[tokio::test]
async fn followed_tasks_survive_a_restart_and_each_result_arrives_once() {
    let mut l = Lab::new().await;
    l.w.set_self_close(false); // lane S: this rule is about a finished task that stays open (task_status, a later turn, a cleared island)
    let islands = l.delegate("Floating Islands prototype (standalone)").await;
    let remote = l.delegate("Heimdall iPhone remote prototype").await;
    let tts = l.delegate("Research: what Reddit recommends for local TTS voices").await;
    let arsenal = l.delegate("Arsenal website (ex-Mobius) with cannon hero").await;
    l.toby_thread("mcp:mobius", "Mobius", 3);
    l.call("t3_thread_send", json!({"threadId":"mcp:mobius","message":"Finish the MCP work overnight, then the rename."})).await.unwrap();
    l.pass().await;
    // Before the quit: one result delivered, one taken by the agent with the acknowledgement lost at the quit.
    l.item(&arsenal, "assistant_message", "completed", "Arsenal site deployed to the preview.", json!({}));
    l.end_run(&arsenal, "completed");
    l.pass().await;
    l.item(&tts, "assistant_message", "completed", "Reddit favours Kokoro and Chatterbox.", json!({}));
    l.end_run(&tts, "completed");
    l.sink.lose_ack.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = l.w.scan_all(&l.p()).await;
    assert_eq!(l.deliveries().len(), 2, "{:?}", l.deliveries());
    // Heimdall is down: the islands task finishes.
    l.item(&islands, "assistant_message", "completed", "Islands demo shows realistic tasks now.", json!({}));
    l.end_run(&islands, "completed");
    l.restart_process();
    l.w.set_self_close(false);
    let status = l.call("task_status", json!({})).await.unwrap();
    for t in [&islands, &remote, &tts, &arsenal] {
        assert!(status.contains(t.as_str()), "{t} still a task after the restart: {status}");
    }
    let (stop, watcher) = l.watcher();
    l.until("the downtime result and the restart notice", |d| {
        d.iter().any(|(id, _)| id.starts_with(&format!("terminal:{islands}:"))) && d.iter().any(|(id, _)| id.starts_with("t3-restarted:"))
    })
    .await;
    // A completion after the restart, through the event-backed wait.
    l.item(&remote, "assistant_message", "completed", "The iPhone remote builds and pairs.", json!({}));
    l.end_run(&remote, "completed");
    l.until("the result after the restart", |d| d.iter().any(|(id, _)| id.starts_with(&format!("terminal:{remote}:")))).await;
    l.item("mcp:mobius", "assistant_message", "completed", "MCP work finished; rename planned.", json!({}));
    l.end_run("mcp:mobius", "completed");
    l.until("the watched thread's reply", |d| d.iter().any(|(id, _)| id.starts_with("terminal:mcp:mobius:"))).await;
    stop.send(true).unwrap();
    watcher.await.unwrap();
    let got = l.deliveries();
    let ids: Vec<&str> = got.iter().map(|(id, _)| id.as_str()).collect();
    for t in [islands.as_str(), remote.as_str(), arsenal.as_str(), "mcp:mobius"] {
        assert_eq!(ids.iter().filter(|id| id.starts_with(&format!("terminal:{t}:"))).count(), 1, "{t}: {ids:?}");
    }
    // The one in flight at the quit: offered again with its own id (so the agent takes it once), never a new id.
    let tts_ids: Vec<&&str> = ids.iter().filter(|id| id.starts_with(&format!("terminal:{tts}:"))).collect();
    assert!(tts_ids.len() <= 2 && tts_ids.iter().all(|id| **id == format!("terminal:{tts}:run:{tts}:1:completed")), "{ids:?}");
    let restarts: Vec<&(String, String)> = got.iter().filter(|(id, _)| id.starts_with("t3-restarted:")).collect();
    assert_eq!(restarts.len(), 1, "{ids:?}");
    // Bug note 2026-11-21T20-25-31: what still runs, then one count. The three done tasks (the downtime one's result
    // went out in the pass before this notice) are not listed again.
    assert_eq!(
        restarts[0].1,
        format!("Heimdall restarted. T3 work you still follow (its results still arrive as notices):\n- task {remote} · 'Heimdall iPhone remote prototype' · working\n- thread mcp:mobius · 'Mobius' · working\n- 3 more are done, their results already reported.")
    );
    // A new agent start in the same app process (a model switch) is not a restart.
    l.restart();
    let (stop, watcher) = l.watcher();
    tokio::time::sleep(Duration::from_millis(500)).await;
    stop.send(true).unwrap();
    watcher.await.unwrap();
    assert_eq!(l.deliveries().iter().filter(|(id, _)| id.starts_with("t3-restarted:")).count(), 1);
    assert_eq!(l.deliveries().len(), got.len(), "nothing again: {:?}", l.deliveries());
}

/// Night 3 review: the restart notice's first drain times out (Pi still starting). It stays in the outbox under its id
/// and the next drain delivers it; a later pass never adds a second restart notice with a fresh id and text. If an
/// Agent Off/On drops it from the outbox before it reached the agent, it is re-armed under the same id.
#[tokio::test]
async fn a_restart_notice_whose_first_drain_fails_goes_out_once() {
    use std::sync::atomic::Ordering::SeqCst;
    for off_on in [false, true] {
        let mut l = Lab::new().await;
        let _task = l.delegate("Followed across a restart").await;
        l.pass().await;
        l.restart_process();
        l.sink.fail_restart.store(true, SeqCst);
        let (stop, watcher) = l.watcher();
        for _ in 0..200 {
            if !l.sink.fail_restart.load(SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!l.sink.fail_restart.load(SeqCst), "the watcher never offered the restart notice");
        stop.send(true).unwrap();
        watcher.await.unwrap();
        assert!(!l.deliveries().iter().any(|(id, _)| id.starts_with("t3-restarted:")), "{:?}", l.deliveries());
        let waiting: Vec<String> = l.w.actions.outbox_undelivered().unwrap().into_iter().filter(|id| id.starts_with("t3-restarted:")).collect();
        assert_eq!(waiting.len(), 1, "{waiting:?}");
        if off_on {
            l.gate.intent(agent::delivery::StopReason::Agent, false);
            l.gate.intent(agent::delivery::StopReason::Agent, true);
        }
        // The next pass (here a new watcher in the same process: an agent start after a model switch) delivers it.
        let (stop, watcher) = l.watcher();
        l.until("the waiting restart notice", |d| d.iter().any(|(id, _)| id.starts_with("t3-restarted:"))).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        stop.send(true).unwrap();
        watcher.await.unwrap();
        let ids: Vec<String> = l.deliveries().into_iter().map(|(id, _)| id).filter(|id| id.starts_with("t3-restarted:")).collect();
        assert_eq!(ids, waiting, "off_on {off_on}");
    }
}

/// Night 3 review: one outbox row the agent cannot take failed the watcher's whole pass at the audit's drain, before
/// the per-run waits were armed, so a followed run's end was seen only at the next 30-second tick. The pass goes on.
#[tokio::test]
async fn an_undeliverable_outbox_row_does_not_keep_the_pass_from_arming_its_waits() {
    let l = Lab::new().await;
    let task = l.delegate("Still running").await;
    *l.sink.refuse.lock().unwrap() = Some("stuck".into());
    l.w.actions.enqueue("stuck", "A notice the agent cannot take now.", &l.p()).unwrap();
    let waited = || l.calls("t3_thread_wait").iter().any(|a| a["threadId"] == task.as_str());
    let (stop, watcher) = l.watcher();
    for _ in 0..100 {
        if waited() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop.send(true).unwrap();
    watcher.await.unwrap();
    assert!(waited(), "the pass ended at the stuck row before it armed the run's wait");
    assert!(l.w.actions.outbox_undelivered().unwrap().contains(&"stuck".to_owned()), "the row waits for a later drain");
}

/// The heartbeat (bug note 01-28-46): a finished run whose notice never reached the agent gets one notice, never a
/// duplicate. A notice dropped from the outbox (a newer delivery epoch: Agent off and on before it went out) goes out
/// once more as `:again`; a finished run nothing reported (the wait saw it end, the scan after it failed) is scanned
/// and reported; delivered ones are left alone, tick after tick.
#[tokio::test]
async fn the_heartbeat_delivers_a_missed_result_once() {
    let l = Lab::new().await;
    let a = l.delegate("Dropped from the outbox").await;
    l.item(&a, "assistant_message", "completed", "Result A.", json!({}));
    l.end_run(&a, "completed");
    // Written while the agent could not take it, then dropped for a newer epoch.
    l.w.actions.detach();
    assert!(l.w.scan_all(&l.p()).await.is_err());
    l.w.actions.attach(l.sink.clone());
    l.gate.intent(agent::delivery::StopReason::Agent, false);
    l.gate.intent(agent::delivery::StopReason::Agent, true);
    l.w.actions.drain(&l.p()).unwrap();
    assert!(l.deliveries().is_empty(), "dropped, never delivered");
    assert_eq!(l.w.actions.outbox_state(&format!("terminal:{a}:run:{a}:1:completed")).unwrap().map(|(d, _)| d), Some(-1));
    // B: its wait saw the run end (the status is recorded), the scan after it never ran.
    let b = l.delegate("Never reported").await;
    l.item(&b, "assistant_message", "completed", "Result B.", json!({}));
    l.end_run(&b, "completed");
    rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap().execute("UPDATE workers SET status='completed' WHERE thread=?", [&b]).unwrap();
    let c = l.delegate("Delivered normally").await;
    l.item(&c, "assistant_message", "completed", "Result C.", json!({}));
    l.end_run(&c, "completed");
    rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap().execute("UPDATE workers SET status='completed' WHERE thread=?", [&c]).unwrap();
    assert_eq!(l.w.heartbeat(&l.p()).await.unwrap(), 3);
    let got = l.deliveries();
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got.iter().any(|(id, t)| *id == format!("terminal:{a}:run:{a}:1:completed:again") && t.contains("Final reply:\n\nResult A.")), "{got:?}");
    assert!(got.iter().any(|(id, t)| *id == format!("terminal:{b}:run:{b}:1:completed") && t.contains("Result B.")), "{got:?}");
    // Ticks and passes after that find nothing to do.
    for _ in 0..3 {
        assert_eq!(l.w.heartbeat(&l.p()).await.unwrap(), 0);
        l.pass().await;
    }
    assert_eq!(l.deliveries().len(), 3, "{:?}", l.deliveries());
}

/// Night pass 3 (21 Oct 04:00:52): the night-pass task's notice said "completed with no reply text" although its last
/// turn had replied. Its brief was longer than one read's 4000 characters; T3 answers a read of the rest of one item
/// with `hasMore: false`, and the reply collection took that for the end of the thread after the first item.
#[tokio::test]
async fn a_brief_longer_than_one_read_does_not_hide_the_final_reply() {
    let l = Lab::new().await;
    let task = l.delegate("Night pass").await;
    l.with(&task, |t| t["items"][0]["text"] = json!(format!("Night pass brief. {}", "Rule. ".repeat(1500))));
    l.item(&task, "assistant_message", "completed", "Working on it.", json!({}));
    l.item(&task, "assistant_message", "completed", "Rebuilt, installed and verified.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].1.contains("completed. Final reply:\n\nRebuilt, installed and verified."), "{}", got[0].1);
}

/// Night pass 3 (21 Oct 04:00:52): four background commands recorded before Heimdall restarted had no output path
/// (`children.output`), so nothing could check them; at the hold limit the notice said the task "still has background
/// work running" although all four had finished 30 minutes earlier. A command nothing can check is named as such,
/// never as running; one whose output file is still being written stays "still running".
#[tokio::test]
async fn background_work_nothing_can_check_is_not_reported_as_running() {
    let l = Lab::new().await;
    let task = l.delegate("Unchecked").await;
    l.item(&task, "command_execution", "completed", "$ scripts/check.sh --tests\nCommand running in background with ID: bx1. Output …", json!({}));
    l.item(&task, "assistant_message", "completed", "Checks are running; I'll report when they finish.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert!(l.deliveries().is_empty(), "held while the background command is fresh");
    l.w.set_hold_timing(0, 0);
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(!got[0].1.contains("still has background work running"), "{}", got[0].1);
    assert!(got[0].1.contains("Heimdall cannot check whether its background work still runs: scripts/check.sh --tests."), "{}", got[0].1);
    assert!(got[0].1.contains("Final reply:\n\nChecks are running"), "{}", got[0].1);
}

/// Night pass 3 (21 Oct 04:00:52): the night-pass result's delivery was not acknowledged in time (the agent runtime
/// was starved), so its notice went out from the outbox later, but the turns it carried stayed in `withheld` for good
/// (runs 1-24 of that task): the bookkeeping after the notice ran only when the delivery was acknowledged at once.
#[tokio::test]
async fn a_result_whose_delivery_failed_once_still_retires_the_turns_it_carried() {
    let l = Lab::new().await;
    let task = l.delegate("Engine research").await;
    let check = l.item(&task, "subagent", "running", "", json!({"title":"Check oMLX"}));
    l.item(&task, "assistant_message", "completed", "Waiting on the oMLX check.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.set_item(&task, &check, "completed");
    l.item(&task, "notification", "completed", "Subagent \"Check oMLX\" finished", json!({}));
    l.new_run(&task);
    l.item(&task, "assistant_message", "completed", "oMLX wins.", json!({}));
    l.end_run(&task, "completed");
    // The agent cannot take it now: written to the outbox, not delivered.
    l.w.actions.detach();
    assert!(l.w.scan_all(&l.p()).await.is_err());
    l.w.actions.attach(l.sink.clone());
    l.w.actions.drain(&l.p()).unwrap();
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].1.contains("Final reply:\n\nEarlier turn:\nWaiting on the oMLX check.\n\nLast turn:\noMLX wins."), "{}", got[0].1);
    let db = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap();
    let left: i64 = db.query_row("SELECT count(*) FROM withheld WHERE thread=?", [&task], |r| r.get(0)).unwrap();
    assert_eq!(left, 0, "the carried turns are retired with the notice");
    let pending: i64 = db.query_row("SELECT count(*) FROM pending_finals WHERE thread=?", [&task], |r| r.get(0)).unwrap();
    assert_eq!(pending, 0);
}

/// Review of the withheld fix (21 Oct): a result whose delivery failed, then Agent Off and On before the outbox drained
/// (its row is dropped for the new epoch): the heartbeat's `:again` notice still carries the earlier turn's reply,
/// and the carried turn is retired once that notice is delivered.
#[tokio::test]
async fn a_failed_result_resent_after_off_and_on_still_carries_the_earlier_turns() {
    let l = Lab::new().await;
    let task = l.delegate("Engine research").await;
    let check = l.item(&task, "subagent", "running", "", json!({"title":"Check oMLX"}));
    l.item(&task, "assistant_message", "completed", "Waiting on the oMLX check.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.set_item(&task, &check, "completed");
    l.item(&task, "notification", "completed", "Subagent \"Check oMLX\" finished", json!({}));
    l.new_run(&task);
    l.item(&task, "assistant_message", "completed", "oMLX wins.", json!({}));
    l.end_run(&task, "completed");
    l.w.actions.detach();
    assert!(l.w.scan_all(&l.p()).await.is_err());
    l.w.actions.attach(l.sink.clone());
    l.gate.intent(agent::delivery::StopReason::Agent, false);
    l.gate.intent(agent::delivery::StopReason::Agent, true);
    l.w.actions.drain(&l.p()).unwrap();
    assert!(l.deliveries().is_empty(), "dropped for the new epoch");
    assert_eq!(l.w.heartbeat(&l.p()).await.unwrap(), 1);
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].0.ends_with(":again"), "{got:?}");
    assert!(got[0].1.contains("Final reply:\n\nEarlier turn:\nWaiting on the oMLX check.\n\nLast turn:\noMLX wins."), "{}", got[0].1);
    l.pass().await;
    let db = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap();
    let left: i64 = db.query_row("SELECT count(*) FROM withheld WHERE thread=?", [&task], |r| r.get(0)).unwrap();
    assert_eq!(left, 0, "retired once the resend is delivered");
}

/// Lab check against a copy of the live store (never the live file): which tasks and threads a restart reloads and
/// the restart notice it would send. `HEIMDALL_T3_DB_COPY=/tmp/copy/t3-workers.sqlite cargo test -p t3 --test tasks
/// live_store_copy -- --ignored --nocapture`. Opening migrates the copy.
#[tokio::test]
#[ignore]
async fn live_store_copy_reloads_its_followed_work() {
    let Ok(path) = std::env::var("HEIMDALL_T3_DB_COPY") else { return };
    let dir = tempfile::tempdir().unwrap();
    let client = Arc::new(Client::new(dir.path().join("runtime.json"), Arc::new(Store::default())).unwrap());
    let actions = Arc::new(Actions::open(&dir.path().join("actions.db")).unwrap());
    let w = Workers::open(std::path::Path::new(&path), client, actions).unwrap();
    println!("{}", w.restart_notice(true).unwrap().unwrap_or_else(|| "(nothing followed)".into()));
}

/// Bug note 20-22-34, replayed from the Mobius thread of 21 Oct (T3 runs 825–829). Heimdall's message (19:34) became
/// run 825, which resumed a sub-agent an earlier run had started (above the watch cursor) and ended 30 s later. Runs
/// 826–828 were started by T3 itself (`Subagent … finished`, `Command … finished`); 828 had the 3 images (19:53).
/// Before: the watch ended with 825's notice and 828 woke nothing. Now each of T3's own follow-up runs is reported
/// (a held one rides in the next), Toby's own next run ends the following, and nothing repeats after a restart.
#[tokio::test]
async fn a_watched_threads_own_follow_up_runs_still_wake_it() {
    let mut l = Lab::new().await;
    l.toby_thread("mobius", "Mobius", 3);
    let worker = l.item("mobius", "subagent", "completed", "", json!({"title":"Fix Qwen int8 orphan-affine load"}));
    l.call("t3_thread_send", json!({"threadId":"mobius","message":"Toby (19:34): ship 16-bit only; stop the 8-bit fix."})).await.unwrap();
    l.reopen("mobius", &worker);
    l.item("mobius", "dynamic_tool", "completed", "{\"toolName\": \"SendMessage\", \"input\": {\"to\": \"abd6a31b\"}}", json!({}));
    l.item("mobius", "assistant_message", "completed", "I've told the worker to stop the 8-bit fix. Next: 3.7.1.", json!({}));
    l.end_run("mobius", "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    assert!(l.deliveries()[0].1.contains("Final reply:\n\nI've told the worker"), "{}", l.deliveries()[0].1);
    // 826: T3 hands over the sub-agent; the turn starts the build and ends.
    l.set_item("mobius", &worker, "completed");
    l.new_run("mobius");
    l.item("mobius", "notification", "completed", "Subagent \"Fix Qwen int8 orphan-affine load\" finished", json!({}));
    l.item("mobius", "assistant_message", "completed", "The Opus worker's 3.7.1 strict build is running; I'll check its result when it finishes.", json!({}));
    l.end_run("mobius", "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 2, "{:?}", l.deliveries());
    assert!(l.deliveries()[1].1.contains("Final reply:\n\nThe Opus worker's 3.7.1 strict build is running"), "{}", l.deliveries()[1].1);
    // 827: the build's notification; 3.7.1 installed, the image test runs in the background (held meanwhile).
    l.new_run("mobius");
    l.item("mobius", "notification", "completed", "Command \"Run strict 3.7.1 release build\" and subagent \"Fix Qwen int8 orphan-affine load\" finished", json!({}));
    l.item("mobius", "command_execution", "completed", "$ peer run haiku --wait - < BRIEF-QWEN-MCP-TEST.md\nCommand running in background with ID: bq1. Output is being written to: /nonexistent/bq1.output.", json!({}));
    l.item("mobius", "assistant_message", "completed", "3.7.1 is installed. The fresh agent is generating the 3 images over MCP now.", json!({}));
    l.end_run("mobius", "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 2, "held for its background test: {:?}", l.deliveries());
    // 828 (19:53): the test's notification; the images exist.
    l.new_run("mobius");
    l.item("mobius", "notification", "completed", "Command \"peer run haiku --wait - < BRIEF-QWEN-MCP-TEST.md\" finished", json!({}));
    l.item("mobius", "assistant_message", "completed", "The 3 images exist: a fresh agent made them over Arsenal 3.7.1's MCP.", json!({}));
    l.end_run("mobius", "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got[2].0.ends_with(":completed") && got[2].0.contains("run:mobius:7"), "{}", got[2].0);
    assert!(got[2].1.contains("Earlier turn:\n3.7.1 is installed.") && got[2].1.contains("Last turn:\nThe 3 images exist"), "{}", got[2].1);
    // A restart reports nothing again.
    l.restart_process();
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().iter().filter(|(id, _)| id.starts_with("terminal:")).count(), 3, "{:?}", l.deliveries());
    // Toby's own next run there: his business, and the thread is no longer followed.
    l.new_run("mobius");
    l.item("mobius", "user_message", "completed", "Toby: what about the hero image?", json!({"createdBy":"user","creationSource":"web"}));
    l.item("mobius", "assistant_message", "completed", "Answer to Toby himself.", json!({}));
    l.end_run("mobius", "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().iter().filter(|(id, _)| id.starts_with("terminal:")).count(), 3, "{:?}", l.deliveries());
    assert!(l.w.restart_notice(true).unwrap().is_none(), "nothing followed after Toby's own turn");
}

/// The follow-up following has an end: quiet for `TRAIL_MS` after its last notice, the thread is Toby's again; and
/// a continuation that ended just before Toby's own turn started is still reported, once.
#[tokio::test]
async fn following_a_watched_thread_ends_after_quiet_or_at_tobys_turn() {
    let l = Lab::new().await;
    l.toby_thread("quiet", "Quiet thread", 2);
    l.call("t3_thread_send", json!({"threadId":"quiet","message":"Check the cache."})).await.unwrap();
    l.item("quiet", "assistant_message", "completed", "Cache checked.", json!({}));
    l.end_run("quiet", "completed");
    l.w.set_trail(0);
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1);
    tokio::time::sleep(Duration::from_millis(5)).await;
    l.pass().await;
    assert!(l.w.restart_notice(true).unwrap().is_none(), "quiet past the trail: no longer followed");
    l.new_run("quiet");
    l.item("quiet", "notification", "completed", "Command \"npm test\" (exit 0) finished", json!({}));
    l.item("quiet", "assistant_message", "completed", "Tests pass.", json!({}));
    l.end_run("quiet", "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());

    l.w.set_trail(60 * 60 * 1000);
    l.toby_thread("busy", "Busy thread", 2);
    l.call("t3_thread_send", json!({"threadId":"busy","message":"Run the benchmark."})).await.unwrap();
    l.item("busy", "assistant_message", "completed", "Benchmark started in the background.", json!({}));
    l.end_run("busy", "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 2);
    // T3's follow-up run ends, then Toby's own turn starts before the next pass.
    l.new_run("busy");
    l.item("busy", "notification", "completed", "Command \"bench\" finished", json!({}));
    l.item("busy", "assistant_message", "completed", "Benchmark: 94 tok/s.", json!({}));
    l.end_run("busy", "completed");
    l.new_run("busy");
    l.item("busy", "user_message", "completed", "Toby: thanks, now the docs.", json!({"createdBy":"user"}));
    l.pass().await;
    l.item("busy", "assistant_message", "completed", "Docs updated.", json!({}));
    l.end_run("busy", "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got[2].1.contains("Final reply:\n\nBenchmark: 94 tok/s.") && !got[2].1.contains("Docs updated"), "{}", got[2].1);
}

/// Bug note 16-38-55, replayed from the iPhone remote task of 21 Oct (runs 15–17): Heimdall's message (16:07) became
/// run 15, which ended "switch Developer Mode on; I'm building" with a waiter in the background; 16 and 17 were
/// started by those waiters' notifications and ended asking Toby again, each with a new waiter. The 30-minute
/// background hold kept every one of those replies until run 19 (16:45). Now a reply held only for background work
/// goes out once `BACKGROUND_HOLD_MS` (a few minutes) has passed, naming the work, and each turn's reply arrives once.
#[tokio::test]
async fn a_reply_held_only_for_a_background_waiter_arrives_within_minutes() {
    assert!(t3::workers::BACKGROUND_HOLD_MS <= 5 * 60 * 1000, "a background waiter must not hold a reply for long");
    let mut l = Lab::new().await;
    let task = l.delegate("Heimdall iPhone remote prototype").await;
    l.item(&task, "assistant_message", "completed", "Unlock the iPhone and keep it on the cable.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1);
    l.w.set_hold_timing(0, 400);
    l.call("t3_thread_send", json!({"threadId":task,"message":"Toby is ready now (16:07): the iPhone is unlocked."})).await.unwrap();
    l.item(&task, "command_execution", "completed", "$ /tmp/hr_wait.sh\nCommand running in background with ID: bi03w9ndy. Output is being written to: /nonexistent/bi03w9ndy.output.", json!({}));
    l.item(&task, "assistant_message", "completed", "The phone reports Developer Mode as off. Switch it on, let it restart and tap Turn On.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "held while the waiter is fresh: {:?}", l.deliveries());
    tokio::time::sleep(Duration::from_millis(500)).await;
    l.pass().await; // past the hold: the children-closed grace starts (0 in tests)
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[1].1.contains("It still has background work running: /tmp/hr_wait.sh") && got[1].1.contains("Switch it on"), "{}", got[1].1);
    // Run 17: the waiter's notification starts a turn that asks again, with a new waiter.
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Command \"Wait for install or the next iOS step\" finished", json!({}));
    l.item(&task, "command_execution", "completed", "$ for i in {1..250}; do grep -q x go.log && break; sleep 15; done\nCommand running in background with ID: bls0f4oba. Output is being written to: /nonexistent/bls0f4oba.output.", json!({}));
    l.item(&task, "assistant_message", "completed", "As of 16:32 the iPhone still says Developer Mode is off. Plug the cable back in.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    l.pass().await; // past the hold: the children-closed grace starts (0 in tests)
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got[2].1.contains("Final reply:\n\nAs of 16:32") && !got[2].1.contains("Earlier turn"), "{}", got[2].1);
    l.restart_process();
    l.w.set_hold_timing(0, 400);
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().iter().filter(|(id, _)| id.starts_with("terminal:")).count(), 3, "{:?}", l.deliveries());
}

/// Bug note 02-50-34 (tools.log 22 Oct 02:49:45: `path` Projects/Heimdall with isolation worktree; T3 failed in
/// "GitWorkflowService.hasCommit (<the Vault>)", the Vault being no repository): `path` in a project's
/// own repository gets T3's worktree isolation; another repository inside a project that is no repository
/// (Projects/Heimdall inside the Vault) never reaches T3 as a worktree, so nothing runs git at the project root:
/// Heimdall makes the worktree from the repository holding `path`, beside it, and the thread is told to work there.
/// A shared task there runs at the root told which folder to work in. An existing worktree of the project's
/// repository binds as one.
#[tokio::test]
async fn delegate_task_binds_only_a_projects_own_repository() {
    let l = Lab::new().await;
    let app = l.dir.path().join("Projects/App");
    std::fs::create_dir_all(app.join("src")).unwrap();
    git(&app, &["init", "-q", "-b", "main"]);
    git(&app, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let app_real = std::fs::canonicalize(&app).unwrap();
    let root_real = std::fs::canonicalize(l.dir.path()).unwrap();
    let iso = json!({"task":"Fix it.","title":"Fix the islands","target":{"model":"claude-opus-5-5"},"path":app.join("src"),"isolation":"worktree"});
    let out = l.w.execute("delegate_task", iso.clone(), "toolu_iso", &l.p()).await.unwrap();
    let launch = &l.calls("t3_thread_launch")[0];
    assert_eq!(launch["workspaceStrategy"], json!({"type":"root"}), "never a T3 worktree of a project that is no repository");
    let brief = launch["message"].as_str().unwrap();
    let branch = brief.split(" on branch ").nth(1).unwrap().split(',').next().unwrap().to_owned();
    assert!(branch.starts_with("heimdall/fix-the-islands-") && branch.len() == "heimdall/fix-the-islands-".len() + 8, "{branch}");
    let folder = root_real.join("Projects").join(format!("App-{}", branch.replace('/', "-")));
    assert!(
        brief.starts_with(&format!("Working folder: {} (a new git worktree of {} on branch {branch}, made for this task; this thread starts in {}; ", folder.join("src").display(), app_real.display(), root_real.display())),
        "{brief}"
    );
    assert!(brief.ends_with("\n\nFix it."), "{brief}");
    assert!(out.contains(&format!(" in its own git worktree {} (branch {branch}).", folder.join("src").display())), "{out}");
    let head = std::process::Command::new("git").arg("-C").arg(&folder).args(["rev-parse", "--abbrev-ref", "HEAD"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&head.stdout).trim(), branch, "the worktree is on its branch");
    assert!(!root_real.join(".git").exists(), "nothing ran git init at the project root");
    // A replay answers from the record: no second launch, no second worktree.
    assert_eq!(l.w.execute("delegate_task", iso, "toolu_iso", &l.p()).await.unwrap(), out);
    assert_eq!(l.calls("t3_thread_launch").len(), 1);
    // A named branch: the worktree is named after it; another task given the same branch does not share it (review of
    // the 22 Oct lane: isolation would be lost).
    let named = json!({"task":"More.","title":"More","target":{"model":"claude-opus-5-5"},"path":app,"isolation":"worktree","branch":"islands/fix"});
    l.call("delegate_task", named.clone()).await.unwrap();
    let launches = l.calls("t3_thread_launch");
    assert!(launches[1]["message"].as_str().unwrap().starts_with(&format!("Working folder: {} (", root_real.join("Projects/App-islands-fix").display())), "{}", launches[1]["message"]);
    let e = l.call("delegate_task", named).await.unwrap_err().to_string();
    assert!(e.starts_with("WORKTREE_BRANCH_IN_USE: branch islands/fix is already checked out at "), "{e}");
    assert_eq!(l.calls("t3_thread_launch").len(), 2);
    // The branch checked out elsewhere is not taken over.
    git(&app, &["branch", "taken"]);
    git(&app, &["worktree", "add", "-q", root_real.join("Elsewhere").to_str().unwrap(), "taken"]);
    let e = l.call("delegate_task", json!({"task":"x","title":"x","target":{"model":"claude-opus-5-5"},"path":app,"isolation":"worktree","branch":"taken"})).await.unwrap_err().to_string();
    assert!(e.starts_with("WORKTREE_BRANCH_IN_USE: branch taken is already checked out at "), "{e}");
    assert_eq!(l.calls("t3_thread_launch").len(), 2, "never launched");
    l.call("delegate_task", json!({"task":"Fix it.","title":"Fix","target":{"model":"claude-opus-5-5"},"path":app})).await.unwrap();
    let launch = &l.calls("t3_thread_launch")[2];
    assert_eq!(launch["workspaceStrategy"], json!({"type":"root"}), "never another repository as worktreePath");
    assert!(launch["message"].as_str().unwrap().starts_with(&format!("Working folder: {} (this thread starts in ", app_real.display())), "{}", launch["message"]);
    assert!(launch["message"].as_str().unwrap().ends_with("\n\nFix it."));
    // A plain folder (no repository) cannot be isolated either.
    let plain = l.dir.path().join("Notes");
    std::fs::create_dir_all(&plain).unwrap();
    let e = l.call("delegate_task", json!({"task":"x","title":"x","target":{"model":"claude-opus-5-5"},"path":plain,"isolation":"worktree"})).await.unwrap_err().to_string();
    assert!(e.starts_with("ISOLATION_UNAVAILABLE: ") && e.contains("is not inside a git repository"), "{e}");

    // The project root is a repository: isolation from anywhere in it; an existing worktree of it binds as one; a
    // folder of its own checkout is the root.
    let root = l.dir.path();
    git(root, &["init", "-q"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let wt = root.join("wt-feature");
    git(root, &["worktree", "add", "-q", "-b", "feature", wt.to_str().unwrap()]);
    let sub = root.join("docs");
    std::fs::create_dir_all(&sub).unwrap();
    l.call("delegate_task", json!({"task":"y","title":"Iso","target":{"model":"claude-opus-5-5"},"path":sub,"isolation":"worktree"})).await.unwrap();
    l.call("delegate_task", json!({"task":"y","title":"Wt","target":{"model":"claude-opus-5-5"},"path":wt})).await.unwrap();
    l.call("delegate_task", json!({"task":"y","title":"Sub","target":{"model":"claude-opus-5-5"},"path":sub})).await.unwrap();
    let launches = l.calls("t3_thread_launch");
    assert_eq!(launches[3]["workspaceStrategy"], json!({"type":"worktree","baseRef":"HEAD","startFromOrigin":false}));
    assert_eq!(launches[4]["workspaceStrategy"], json!({"type":"existing_worktree","worktreePath":std::fs::canonicalize(&wt).unwrap()}));
    assert_eq!(launches[5]["workspaceStrategy"], json!({"type":"root"}));
    assert_eq!(launches[5]["message"], "y", "a folder T3 binds needs no note");
    // With the default task prompt (docs/skills.md) the folder line belongs to the task, below the prompt's rule.
    l.w.set_brief_preamble("Rules.");
    l.call("delegate_task", json!({"task":"Fix it.","title":"Fix","target":{"model":"claude-opus-5-5"},"path":app})).await.unwrap();
    let ruled = l.calls("t3_thread_launch").last().unwrap()["message"].as_str().unwrap().to_owned();
    assert!(ruled.starts_with(&format!("Rules.\n\n{}\n\n---\n\nWorking folder: {} (", t3::workers::AVOID_APPROVALS, app_real.display())) && ruled.ends_with("\n\nFix it."), "{ruled}");
}

/// Bug note 22 Oct 15:35, replayed from the Voxtral research task (mcp:3bf45699, run 3): the turn launched an Explore
/// sub-agent and worked beside it; the sub-agent closed at 15:30:01, the parent ran more commands and model calls
/// after that (it read the sub-agent's result inside the turn), and the turn ended at 15:34:03. T3 started no turn
/// to hand the sub-agent over, yet the result was held for the 45 s grace and went out on the next 30 s pass after
/// it, at 15:35:14, after Toby had already asked. A sub-agent whose result the turn took in delays nothing.
#[tokio::test]
async fn a_background_sub_agent_the_turn_read_itself_delays_nothing() {
    let l = Lab::new().await;
    l.w.set_hold_timing(45_000, 60 * 60 * 1000);
    let task = l.delegate("Research: Mistral's Voxtral voice agent pipeline").await;
    l.item(&task, "reasoning", "completed", "I'll do the direct search myself while an Explore agent looks in parallel.", json!({}));
    let explore = l.item(&task, "subagent", "running", "", json!({"title":"Find shelved streaming pipeline"}));
    l.item(&task, "command_execution", "completed", "$ sed -n 1,200p lab/latency/MAP.md\n# Where a voice request's time goes", json!({}));
    l.item(&task, "reasoning", "completed", "That 7.5 s figure came from a fit, not a measurement.", json!({}));
    l.pass().await;
    l.set_item(&task, &explore, "completed");
    // After it closed: a command ends, then a new model call (the sub-agent's result rides on it).
    l.item(&task, "command_execution", "completed", "$ python3 -I /tmp/latan.py\nmedian 4.9 s", json!({}));
    l.item(&task, "reasoning", "completed", "The shelved sliding-window pipeline re-decodes the last 8 seconds.", json!({}));
    l.item(&task, "assistant_message", "completed", "Toby was right: the cache is warm on 98% of calls.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "held for the grace though the turn read its sub-agent: {got:?}");
    assert!(got[0].1.contains("Final reply:\n\nToby was right"), "{}", got[0].1);
}

/// The same bug note's timing, through the app's watcher: a result is never left for the next 30 s pass. A run that
/// ends after its event-backed wait timed out is seen at once (the wait is re-armed, not left to the next pass), and
/// a result held for the short grace (a background sub-agent closed just before the turn ended, the case T3 hands
/// over in a turn of its own) goes out when the grace ends.
#[tokio::test]
async fn results_go_out_within_seconds_not_at_the_next_pass() {
    let l = Lab::new().await;
    let terminal = |d: &[(String, String)]| d.iter().filter(|(id, _)| id.starts_with("terminal:")).count();
    let plain = l.delegate("Plain").await;
    let (stop, watcher) = l.watcher();
    // The fake's wait times out after 3 s; the run ends after that.
    tokio::time::sleep(Duration::from_millis(3600)).await;
    l.item(&plain, "assistant_message", "completed", "Done.", json!({}));
    let ended = std::time::Instant::now();
    l.end_run(&plain, "completed");
    l.until("the plain result", |d| terminal(d) == 1).await;
    assert!(ended.elapsed() < Duration::from_secs(2), "seen {:?} after the run ended", ended.elapsed());

    l.w.set_hold_timing(1500, 60 * 60 * 1000);
    let task = l.delegate("Beside").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let helper = l.item(&task, "subagent", "running", "", json!({"title":"Helper"}));
    l.item(&task, "command_execution", "completed", "$ ls\nok", json!({}));
    l.set_item(&task, &helper, "completed");
    l.item(&task, "assistant_message", "completed", "Helper's answer folded in: done.", json!({}));
    let ended = std::time::Instant::now();
    l.end_run(&task, "completed");
    l.until("the held result", |d| terminal(d) == 2).await;
    let took = ended.elapsed();
    stop.send(true).unwrap();
    watcher.await.unwrap();
    assert!(took >= Duration::from_millis(1400) && took < Duration::from_secs(4), "held result went out {took:?} after the run ended (grace 1.5 s)");
}

/// Bug note 2026-10-30T21-56-20: three climbs ran with no job island. The relay had started them with T3's own
/// `delegate_task` (children `thread:delegated-task:…` of the relay thread) and later woke them with sends, so
/// Heimdall's tools never saw them start. The observer's pass gives every run of a thread working for Heimdall its
/// island once: the relay's T3 children (a new run in an old one too) and Heimdall's own tasks restarted from inside
/// T3. Native sub-agents, a task's own sub-agents and Toby's threads get none, and no run gets a second call.
#[tokio::test]
async fn every_run_working_for_heimdall_gets_its_island_once() {
    let l = Lab::new().await;
    let started: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let seen = started.clone();
    l.w.on_task_started(Arc::new(move |t, title, _| {
        seen.lock().unwrap().push((t.into(), title.into()));
        None
    }));
    l.toby_thread("relay", t3::observer::RELAY_TITLES[1], 1);
    l.toby_thread("toby", "Toby's research", 1);
    let climb = "thread:delegated-task:command%3Amcp%3Arelay%3Adelegate-task%3A1";
    l.sub_thread(climb, "Heimdall website: climb", "relay", "running", json!([]));
    l.with(climb, |t| t["creationSource"] = json!("mcp"));
    // The relay's native sub-agent (Claude's Agent tool) and a T3 child of Toby's own thread.
    l.sub_thread("native", "Explore the menu", "relay", "running", json!([]));
    l.with("native", |t| t["creationSource"] = json!("provider"));
    l.sub_thread("thread:delegated-task:toby-child", "Toby's child", "toby", "running", json!([]));
    l.with("thread:delegated-task:toby-child", |t| t["creationSource"] = json!("mcp"));
    let task = l.delegate("Arsenal site").await;
    assert_eq!(started.lock().unwrap().len(), 1, "delegate_task's own island");

    l.w.observe_for_tests(&l.p()).await.unwrap();
    l.w.observe_for_tests(&l.p()).await.unwrap();
    assert_eq!(
        *started.lock().unwrap(),
        [(task.clone(), "Arsenal site".to_string()), (climb.to_string(), "Heimdall website: climb".to_string())],
        "the relay's climb once, over two passes; the task's run already had its island"
    );
    // The climb's run ends and the relay wakes the old thread (T3's own t3_thread_send); a Heimdall task restarted
    // from inside T3 likewise.
    l.end_run(climb, "completed");
    l.new_run(climb);
    l.end_run(&task, "completed");
    l.new_run(&task);
    l.w.observe_for_tests(&l.p()).await.unwrap();
    l.w.observe_for_tests(&l.p()).await.unwrap();
    let got = started.lock().unwrap().clone();
    assert_eq!(got.len(), 4, "{got:?}");
    assert!(got[2..].contains(&(climb.to_string(), "Heimdall website: climb".to_string())), "{got:?}");
    assert!(got[2..].contains(&(task.clone(), "Arsenal site".to_string())), "{got:?}");
    // The relay thread's title was read from its listing, never by a read of its own.
    assert!(l.calls("t3_thread_read").iter().all(|a| a["threadId"] != "relay"));
}

/// Toby, 14 Dec 18:10: only workers Heimdall manages directly reach his surfaces. Root cause: Heimdall's own task
/// "Heimdall relay audit · Astra and Opus [heimdall:…]" (top level, made over MCP, a `workers` task but not in
/// `owned_threads`) begins like a relay title, so the installed store cached it as a relay (`relay_parents` 1) and its
/// own T3 sub-agents got job islands and phone task frames as if the relay had started them. Ownership comes first on
/// every path: the stale cache is ignored and corrected, the task's sub-agents and their descendants are nested, the
/// relay's own T3 job is direct, and each verdict is on record before the hook runs.
#[tokio::test]
async fn a_task_titled_like_the_relay_is_no_relay_and_its_sub_agents_stay_its_own() {
    let l = Lab::new().await;
    l.w.set_self_close(false);
    let started: Arc<Mutex<Vec<(String, Option<bool>)>>> = Arc::default();
    let seen = started.clone();
    let w = Arc::downgrade(&l.w);
    l.w.on_task_started(Arc::new(move |t, _, _| {
        // The verdict the app would ask for at the hook: already recorded.
        let verdict = w.upgrade().unwrap().worker_surface(t).unwrap();
        seen.lock().unwrap().push((t.into(), verdict));
        None
    }));
    l.toby_thread("relay", t3::observer::RELAY_TITLES[1], 1);
    l.with("relay", |t| t["creationSource"] = json!("mcp"));
    let audit = l.delegate(&format!("{} audit · Astra and Opus", t3::observer::RELAY_TITLES[1])).await;
    l.with(&audit, |t| {
        assert!(t["title"].as_str().unwrap().starts_with(t3::observer::RELAY_TITLES[1]) && t["title"].as_str().unwrap().contains("[heimdall:"));
        t["creationSource"] = json!("mcp");
    });
    let db = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM owned_threads WHERE thread=?", [&audit], |r| r.get::<_, i64>(0)).unwrap(), 0, "as installed: no owned_threads row");
    // The installed store's wrong verdict.
    db.execute("INSERT OR REPLACE INTO relay_parents VALUES(?,1)", [&audit]).unwrap();
    let child = "thread:delegated-task:command%3Aaudit%3Adelegate-task%3A1";
    l.sub_thread(child, "Opus review", &audit, "running", json!([]));
    l.with(child, |t| t["creationSource"] = json!("mcp"));
    let grandchild = "thread:delegated-task:command%3Aaudit-child%3Adelegate-task%3A1";
    l.sub_thread(grandchild, "Opus review's helper", child, "running", json!([]));
    l.with(grandchild, |t| t["creationSource"] = json!("mcp"));
    let direct = "thread:delegated-task:command%3Amcp%3Arelay%3Adelegate-task%3A7";
    l.sub_thread(direct, "Heimdall website: climb", "relay", "running", json!([]));
    l.with(direct, |t| t["creationSource"] = json!("mcp"));

    // The cached relay verdict loses to ownership on the on-demand path too, and is corrected there.
    assert_eq!(l.w.worker_surface(child).unwrap(), None, "never judged yet");
    assert_eq!(l.w.check_worker_surface(child).await.unwrap(), Some(false));
    assert_eq!(db.query_row("SELECT relay FROM relay_parents WHERE thread=?", [&audit], |r| r.get::<_, bool>(0)).unwrap(), false);

    db.execute("UPDATE relay_parents SET relay=1 WHERE thread=?", [&audit]).unwrap();
    l.w.observe_for_tests(&l.p()).await.unwrap();
    l.w.observe_for_tests(&l.p()).await.unwrap();
    assert_eq!(
        *started.lock().unwrap(),
        [(audit.clone(), Some(true)), (direct.to_string(), Some(true))],
        "the task once (delegate_task) and the relay's own job once; no island or phone frame for the task's sub-agents"
    );
    assert_eq!(l.w.worker_surface(&audit).unwrap(), Some(true));
    assert_eq!(l.w.worker_surface(child).unwrap(), Some(false));
    assert_eq!(l.w.worker_surface(grandchild).unwrap(), Some(false), "a descendant of a nested sub-agent");
    assert_eq!(l.w.worker_surface(direct).unwrap(), Some(true));
    assert_eq!(l.w.worker_surface("relay").unwrap(), None, "the relay is no job");
    assert_eq!(db.query_row("SELECT relay FROM relay_parents WHERE thread=?", [&audit], |r| r.get::<_, bool>(0)).unwrap(), false);

    // A new run of the nested child (woken inside T3) still gets nothing; the relay's job's new run gets its island.
    l.end_run(child, "completed");
    l.new_run(child);
    l.end_run(direct, "completed");
    l.new_run(direct);
    l.w.observe_for_tests(&l.p()).await.unwrap();
    let got = started.lock().unwrap().clone();
    assert_eq!(got.len(), 3, "{got:?}");
    assert_eq!(got[2], (direct.to_string(), Some(true)));

    // The task closed and bound to an island: its title never hides its question from the relay.
    l.item(&audit, "assistant_message", "completed", "Audit written.", json!({}));
    l.end_run(&audit, "completed");
    l.pass().await;
    db.execute("UPDATE workers SET archived=1 WHERE thread=?", [&audit]).unwrap();
    l.new_run(&audit);
    l.with(&audit, |t| { t["runs"].as_array_mut().unwrap().last_mut().unwrap()["status"] = json!("waiting"); t["pending"] = json!(["req-audit"]); });
    l.w.set_island_threads(&[audit.clone()]).unwrap();
    db.execute("UPDATE observer_meta SET value=value-60000 WHERE key='last_wake'", []).unwrap();
    l.w.observe_for_tests(&l.p()).await.unwrap();
    let got = l.deliveries();
    assert!(got.iter().any(|(_, t)| t.contains(&format!("[thread {audit}, request req-audit]"))), "{got:?}");
}

/// Toby, 14 Dec 18:10: verdicts outlive a restart, so the islands the app restores are judged from records alone, and
/// rows an older build left (a task cached as a relay, its sub-agent judged direct) are corrected when the store
/// opens. A binding never judged is classified on demand from T3's parent links: the relay's own job (finished, too)
/// is direct, its sub-agent nested, top-level threads Heimdall did not start and the relay are unknown, as is a thread
/// T3 no longer has. A nested sub-agent's finished run and question wake nothing although an old island is bound.
#[tokio::test]
async fn surface_verdicts_survive_a_restart_and_stale_rows_are_judged_again() {
    let mut l = Lab::new().await;
    l.w.set_self_close(false);
    l.toby_thread("relay", t3::observer::RELAY_TITLES[1], 1);
    l.toby_thread("toby", "Toby's research", 1);
    let task = l.delegate("Arsenal site").await;
    let job = "thread:delegated-task:command%3Arelay%3Adelegate-task%3Ajob";
    l.sub_thread(job, "Relay's job", "relay", "completed", json!([]));
    l.with(job, |t| t["creationSource"] = json!("mcp"));
    let nested = "thread:delegated-task:command%3Atask%3Adelegate-task%3A1";
    l.sub_thread(nested, "Task's helper", &task, "completed", json!([]));
    l.with(nested, |t| t["creationSource"] = json!("mcp"));
    let deep = "thread:delegated-task:command%3Ajob%3Adelegate-task%3A1";
    l.sub_thread(deep, "Job's helper", job, "waiting", json!(["req-deep"]));
    l.with(deep, |t| t["creationSource"] = json!("mcp"));
    {
        let db = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap();
        db.execute("INSERT OR REPLACE INTO relay_parents VALUES(?,1)", [&task]).unwrap();
        db.execute("INSERT OR REPLACE INTO worker_surface(thread,direct,parent,ms) VALUES(?,1,?,0)", [nested, task.as_str()]).unwrap();
    }
    l.restart_process();
    let reads = l.calls("t3_thread_read").len();
    assert_eq!(l.w.worker_surface(nested).unwrap(), Some(false), "the stale direct row, corrected when the store opened");
    assert_eq!(l.w.worker_surface(&task).unwrap(), Some(true));
    assert_eq!(l.w.worker_surface(job).unwrap(), None, "never judged");
    assert_eq!(l.calls("t3_thread_read").len(), reads, "worker_surface reads no T3");
    let db = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap();
    assert_eq!(db.query_row("SELECT relay FROM relay_parents WHERE thread=?", [&task], |r| r.get::<_, bool>(0)).unwrap(), false);

    assert_eq!(l.w.check_worker_surface(job).await.unwrap(), Some(true), "the relay's finished job");
    assert_eq!(l.w.check_worker_surface(deep).await.unwrap(), Some(false));
    assert_eq!(l.w.check_worker_surface("toby").await.unwrap(), None);
    assert_eq!(l.w.check_worker_surface("relay").await.unwrap(), None);
    assert_eq!(l.w.check_worker_surface("gone").await.unwrap(), None);
    l.restart_process();
    assert_eq!(l.w.worker_surface(job).unwrap(), Some(true));
    assert_eq!(l.w.worker_surface(deep).unwrap(), Some(false));

    // A stale island bound to the nested sub-agents: neither the finished run nor the question wakes the relay.
    l.w.set_island_threads(&[nested.to_string(), deep.to_string()]).unwrap();
    l.w.observe_for_tests(&l.p()).await.unwrap();
    l.new_run(nested);
    l.w.observe_for_tests(&l.p()).await.unwrap();
    l.item(nested, "assistant_message", "completed", "Helper's result.", json!({}));
    l.end_run(nested, "completed");
    db.execute("UPDATE observer_meta SET value=value-60000 WHERE key='last_wake'", []).unwrap();
    l.w.observe_for_tests(&l.p()).await.unwrap();
    let got = l.deliveries();
    assert!(!got.iter().any(|(_, t)| t.contains("req-deep") || t.contains("Helper's result") || t.contains(nested)), "{got:?}");
}

/// Toby, 2 Nov 06:35 ("figure out why they are not closing themself after the islands responsible for a job have been
/// cleared"): 36 finished task threads piled up. A task whose job island Toby closed is archived by Heimdall itself
/// once it is finished and its result went out; a task still at work, waiting on its sub-agents or on a question is
/// never stopped, and is archived only when it has finished and been reported. Toby's own threads are never touched.
#[tokio::test]
async fn closing_a_paused_task_preserves_the_explicit_play_path() {
    let l = Lab::new().await;
    l.w.set_self_close(false);
    let task = l.delegate("Paused fixture").await;
    l.item(&task, "assistant_message", "completed", "Fixture ready.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.w.control_job(&task, "pause").await.unwrap();
    assert!(l.w.clear_task(&task).unwrap());
    assert!(l.w.archive_cleared().await.unwrap().is_empty());
    assert!(l.calls("t3_thread_organize").is_empty());
    assert!(l.calls("t3_thread_send").is_empty());
    l.w.control_job(&task, "play").await.unwrap();
    assert_eq!(l.calls("t3_thread_send").len(), 1);
    let db = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap();
    assert_eq!(db.query_row("SELECT count(*) FROM cleared WHERE thread=?", [&task], |r|r.get::<_,i64>(0)).unwrap(),0);
    l.item(&task, "assistant_message", "completed", "Resumed fixture ready.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert!(l.w.archive_cleared().await.unwrap().is_empty());
    assert!(l.calls("t3_thread_organize").is_empty());
}

#[tokio::test]
async fn a_cleared_task_is_archived_once_finished_and_reported_and_never_stopped() {
    let l = Lab::new().await;
    l.w.set_self_close(false); // lane S: this rule is about a finished task that stays open (task_status, a later turn, a cleared island)
    // Finished and reported: archived at once.
    let done = l.delegate("Disk cleanup").await;
    l.item(&done, "assistant_message", "completed", "Freed 12 GB.", json!({}));
    l.end_run(&done, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1);
    assert!(l.w.clear_task(&done).unwrap());
    assert_eq!(l.w.archive_cleared().await.unwrap(), vec!["Disk cleanup".to_string()]);
    assert_eq!(l.calls("t3_thread_organize"), vec![json!({"threadId":done,"action":"archive"})]);
    assert_eq!(l.call("task_status", json!({})).await.unwrap(), "No open tasks.");

    // Still running when Toby clears its island: nothing is interrupted or archived while it works.
    let running = l.delegate("Voice benchmark").await;
    assert!(l.w.clear_task(&running).unwrap());
    l.pass().await;
    assert!(l.w.archive_cleared().await.unwrap().is_empty());
    assert!(l.calls("t3_thread_interrupt").is_empty(), "a cleared island never stops its task");
    assert_eq!(l.calls("t3_thread_organize").len(), 1);
    // Its turn ends while its sub-agent still works: held, not reported, not archived.
    let agent = l.item(&running, "subagent", "running", "", json!({"title":"Measure Kokoro","subagentId":"node:k"}));
    l.item(&running, "assistant_message", "completed", "Waiting on the Kokoro numbers.", json!({}));
    l.end_run(&running, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    assert_eq!(l.calls("t3_thread_organize").len(), 1, "waiting on a sub-agent: still open");
    // The sub-agent finishes and T3's hand-over turn has the result: reported first, then archived on that pass.
    l.set_item(&running, &agent, "completed");
    l.new_run(&running);
    l.item(&running, "notification", "completed", "Subagent \"Measure Kokoro\" finished", json!({}));
    l.item(&running, "assistant_message", "completed", "Kokoro: 210x real time.", json!({}));
    l.end_run(&running, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[1].1.contains("Kokoro: 210x real time."), "{got:?}");
    assert_eq!(l.calls("t3_thread_organize").last().unwrap(), &json!({"threadId":running,"action":"archive"}));
    assert_eq!(l.call("task_status", json!({})).await.unwrap(), "No open tasks.");
    assert!(l.calls("t3_thread_interrupt").is_empty());

    // Finished but asking Toby a question: kept open.
    let asks = l.delegate("Pick a voice").await;
    l.item(&asks, "assistant_message", "completed", "Warm or bright?", json!({}));
    l.end_run(&asks, "completed");
    l.pass().await;
    l.with(&asks, |t| t["pending"] = json!(["req-1"]));
    assert!(l.w.clear_task(&asks).unwrap());
    assert!(l.w.archive_cleared().await.unwrap().is_empty(), "an open question keeps the task");
    l.with(&asks, |t| t["pending"] = json!([]));
    assert_eq!(l.w.archive_cleared().await.unwrap(), vec!["Pick a voice".to_string()]);

    // Cleared, then given more work before it was archived: the new run shows on an island again, so it stays open.
    let more = l.delegate("Arsenal page").await;
    l.with(&more, |t| t["pending"] = json!(["req-2"]));
    l.item(&more, "assistant_message", "completed", "Which hero image?", json!({}));
    l.end_run(&more, "completed");
    l.pass().await;
    assert!(l.w.clear_task(&more).unwrap());
    l.with(&more, |t| t["pending"] = json!([]));
    l.call("t3_thread_send", json!({"threadId":more,"message":"Use the dark one, then add the pricing row."})).await.unwrap();
    l.end_run(&more, "completed");
    l.item(&more, "assistant_message", "completed", "Pricing row added.", json!({}));
    l.pass().await;
    l.pass().await;
    assert!(l.deliveries().iter().any(|(_, t)| t.contains("Pricing row added.")), "{:?}", l.deliveries());
    assert!(l.w.archive_cleared().await.unwrap().is_empty(), "new work after the clear: kept open");
    assert!(l.call("task_status", json!({})).await.unwrap().contains("'Arsenal page'"));

    // Toby's own thread, and a task already archived: not marked.
    l.toby_thread("toby", "Toby's research", 1);
    assert!(!l.w.clear_task("toby").unwrap());
    assert!(!l.w.clear_task(&done).unwrap());
}

/// Bug note 2026-11-04T18-30-26 ('Beauty climb', 4 Nov 17:55): pending approvals in Heimdall's task threads never
/// woke the agent. The hook answered the rm prompt and the command ran, so that card is no wait; but a real prompt
/// beside it (here one whose card is not in the thread's activity, as a sub-agent's) was hidden by it. Every real wait
/// wakes once per request with the command, Claude's reason and the link that opens the thread, and the task's island
/// can read it (`approval_wait`) until the prompt is gone.
#[tokio::test]
async fn a_task_waiting_on_an_approval_wakes_once_per_request_with_its_command() {
    let l = Lab::new().await;
    let task = l.delegate("Beauty climb").await;
    l.with(&task, |t| t["link"] = json!("<t3-thread://v2/env/beauty>"));
    let card = |call: &str| format!("turn-item:runtime-request:runtime-request%3Aprovider%3AclaudeAgent%3Anative-request%3A{call}%3Ad555");
    let command = |call: &str| format!("turn-item:provider:claudeAgent:native-item:{call}");
    // The hook's answered card: its command ran, T3 still counts it.
    l.item(&task, "command_execution", "completed", "$ sed -i '' 's|rm -f $S/x|y|' tools/render.sh", json!({"itemId":command("toolu_A")}));
    l.item(&task, "approval_request", "waiting", "sed -i … Dangerous rm operation on possibly-empty variable path", json!({"itemId":card("toolu_A")}));
    l.with(&task, |t| t["approvals"] = json!(1));
    l.pass().await;
    let approvals = |l: &Lab| l.deliveries().into_iter().filter(|(id, _)| id.starts_with("approval:")).collect::<Vec<_>>();
    assert!(approvals(&l).is_empty(), "the hook's answered card is no wait: {:?}", l.deliveries());
    assert_eq!(l.w.approval_wait(&task).unwrap(), None);
    // A second prompt T3 counts, its card not in this thread's activity: a wait, though the answered card is in view.
    l.with(&task, |t| t["approvals"] = json!(2));
    l.pass().await;
    let got = approvals(&l);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("approval:{task}:run:{task}:1"));
    assert!(got[0].1.contains("'Beauty climb'") && got[0].1.contains("waits for an approval") && got[0].1.contains("Only Toby can approve it, in T3 itself") && got[0].1.contains("open the thread for them with `open \"t3code://threads/env/beauty\"`"), "{}", got[0].1);
    // A real prompt with its card: a wake of its own, with the command and the reason.
    l.item(&task, "command_execution", "running", "$ rm -f $S/$w-t9*.png", json!({"itemId":command("toolu_B")}));
    l.item(&task, "approval_request", "waiting", "rm -f $S/$w-t9*.png\nDangerous rm operation on possibly-empty variable path: $S/$w-t9*.png", json!({"itemId":card("toolu_B")}));
    l.with(&task, |t| t["approvals"] = json!(3));
    l.pass().await;
    l.pass().await;
    let got = approvals(&l);
    assert_eq!(got.len(), 2, "one wake per request, never repeated: {got:?}");
    let b = got.iter().find(|(id, _)| id == &format!("approval:{task}:run:{task}:1:toolu_B")).expect("the card's own wake");
    assert!(b.1.contains("It asks: rm -f $S/$w-t9*.png Dangerous rm operation on possibly-empty variable path"), "{}", b.1);
    let wait = l.w.approval_wait(&task).unwrap().expect("the island's record");
    assert_eq!(wait.link.as_deref(), Some("t3-thread://v2/env/beauty"));
    assert!(wait.text.as_deref().is_some_and(|t| t.starts_with("rm -f $S/$w-t9*.png Dangerous rm")), "{wait:?}");
    // The run ends: no wait any more, and its result wakes as usual.
    l.item(&task, "assistant_message", "completed", "Climb done.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.w.approval_wait(&task).unwrap(), None);
    assert!(l.deliveries().iter().any(|(id, text)| id.starts_with("terminal:") && text.contains("Climb done.")), "{:?}", l.deliveries());
}

/// Bug note 2026-11-04T22-25-15 (setup-wizard task, 4 Nov 22:22): T3 queued its own turn to hand over a finished
/// sub-agent while the task's turn still ran, then cancelled that queued turn before it started. T3's thread status
/// is its latest run's, so the task read "cancelled" while its turn (and its work) went on, and once that turn ended
/// the dropped run would have been reported as the task's ending. A run that never started is no state: the task
/// stays working, nothing terminal goes out, and the turn that ran brings the result.
#[tokio::test]
async fn a_queued_run_t3_cancelled_before_it_started_is_not_the_tasks_ending() {
    let l = Lab::new().await;
    let task = l.delegate("Rebuild setup wizard").await;
    let first = format!("run:{task}:1");
    let helper = l.item(&task, "subagent", "running", "", json!({"title":"Rebuild native wizard"}));
    l.pass().await;
    l.set_item(&task, &helper, "completed");
    let dropped = l.queue_run(&task);
    l.set_run(&task, &dropped, "cancelled");
    l.pass().await;
    l.pass().await;
    assert!(l.deliveries().is_empty(), "nothing ended: {:?}", l.deliveries());
    let status = l.call("task_status", json!({"taskId":task})).await.unwrap();
    assert!(status.contains("· working") && !status.contains("cancelled"), "{status}");
    l.item_in(&task, &first, "assistant_message", "completed", "The wizard is rebuilt.", json!({}));
    l.set_run(&task, &first, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("terminal:{task}:{first}:completed"));
    assert!(got[0].1.contains("completed") && got[0].1.contains("The wizard is rebuilt."), "{}", got[0].1);
    assert!(!got.iter().any(|(id, _)| id.contains("cancelled")), "{got:?}");
}

/// Bug note 2026-12-08T18-49-11: 'SplashBar smooth' left a download running in the background, Heimdall's queued
/// follow-up was cancelled by T3 before it started, and the task read cancelled from then on. Every pass took that
/// branch and returned before its background commands were checked again, so the download that ended stayed in
/// Heimdall's record and its job island stayed "running" for three hours, across a restart.
#[tokio::test]
async fn a_task_whose_follow_up_t3_dropped_still_settles_its_background_commands() {
    let mut l = Lab::new().await;
    let task = l.delegate("SplashBar smooth switch").await;
    let mut download = Background::start(l.dir.path(), "bqcf");
    l.item(&task, "command_execution", "completed", &download.item("curl -L --fail -o model.gguf https://example.invalid/m", "bqcf"), json!({}));
    l.call("t3_call", json!({"tool":"t3_thread_send","args":{"threadId":task,"message":"Carry on with the Q4 pick.","mode":"queue"}})).await.unwrap();
    l.with(&task, |t| {
        let r = t["runs"].as_array_mut().unwrap().last_mut().unwrap();
        r["status"] = json!("cancelled");
        r["startedAt"] = json!(null);
        r["completedAt"] = json!(iso(0));
    });
    l.item(&task, "assistant_message", "completed", "Both jobs are done.", json!({}));
    l.set_run(&task, &format!("run:{task}:1"), "completed");
    l.pass().await;
    assert_eq!(l.w.background_work(&task).unwrap(), 1, "the download runs");
    l.restart_process();
    download.finish();
    l.pass().await;
    l.pass().await;
    assert_eq!(l.w.background_work(&task).unwrap(), 0, "the download ended: nothing keeps the island running");
}

/// Review 5 Nov (b): Heimdall's own follow-up into a finished task, cancelled by T3 before it started. The task no
/// longer reads "completed" with the earlier turn's result: it reads cancelled, and one notice says nothing of the
/// message ran, so it can be sent again. Also when the message was queued behind the turn that was still running:
/// that turn's own result still goes out first, once.
#[tokio::test]
async fn heimdalls_own_message_t3_dropped_before_it_started_reads_cancelled() {
    let l = Lab::new().await;
    let task = l.delegate("Disk cleanup").await;
    l.item(&task, "assistant_message", "completed", "Freed 12 GB.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1);
    l.call("t3_call", json!({"tool":"t3_thread_send","args":{"threadId":task,"message":"Also clear the Xcode caches."}})).await.unwrap();
    // T3 drops it before the provider starts it.
    l.with(&task, |t| {
        let r = t["runs"].as_array_mut().unwrap().last_mut().unwrap();
        r["status"] = json!("cancelled");
        r["startedAt"] = json!(null);
        r["completedAt"] = json!(iso(0));
    });
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[1].0, format!("terminal:{task}:run:{task}:2:cancelled"));
    assert!(got[1].1.contains("cancelled Heimdall's message before it started") && !got[1].1.contains("Freed 12 GB"), "{}", got[1].1);
    let status = l.call("task_status", json!({"taskId":task})).await.unwrap();
    assert!(status.contains("cancelled") && !status.contains("completed"), "{status}");

    // Queued behind a turn that is still running, then dropped when that turn ends.
    let busy = l.delegate("Voice benchmark").await;
    let first = format!("run:{busy}:1");
    l.call("t3_call", json!({"tool":"t3_thread_send","args":{"threadId":busy,"message":"Then try Kokoro too.","mode":"queue"}})).await.unwrap();
    let queued = format!("run:{busy}:2");
    l.item_in(&busy, &first, "assistant_message", "completed", "Supertonic: 120x real time.", json!({}));
    l.set_run(&busy, &first, "completed");
    l.set_run(&busy, &queued, "cancelled");
    l.pass().await;
    l.pass().await;
    let mine: Vec<_> = l.deliveries().into_iter().filter(|(id, _)| id.contains(&busy)).collect();
    assert_eq!(mine.len(), 2, "{mine:?}");
    assert!(mine[0].0 == format!("terminal:{busy}:{first}:completed") && mine[0].1.contains("Supertonic: 120x"), "{mine:?}");
    assert_eq!(mine[1].0, format!("terminal:{busy}:{queued}:cancelled"));
}

/// Review 5 Nov (a): a result recorded against a run T3 dropped before it started (as before the never-started rule)
/// must not make the earlier run look newer: the cleared, reported task is archived. A run T3 itself dropped (not
/// Heimdall's message) is still no ending.
#[tokio::test]
async fn a_result_recorded_against_a_dropped_run_still_lets_the_task_be_archived() {
    let l = Lab::new().await;
    let task = l.delegate("Rebuild setup wizard").await;
    let first = format!("run:{task}:1");
    l.item_in(&task, &first, "assistant_message", "completed", "The wizard is rebuilt.", json!({}));
    l.set_run(&task, &first, "completed");
    // T3 queues and drops its own hand-over turn, and an older build's pass recorded the task's ending against it.
    let dropped = l.queue_run(&task);
    l.set_run(&task, &dropped, "cancelled");
    {
        // What it wrote: the latest run (the dropped one), T3's status, and the notice that went out for it.
        let db = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap();
        db.execute("UPDATE workers SET run=?,status='cancelled' WHERE thread=?", [&dropped, &task]).unwrap();
        db.execute("INSERT INTO notices VALUES(?,?,?,'terminal')", [format!("terminal:{task}:{dropped}:cancelled"), task.clone(), dropped.clone()]).unwrap();
    }
    l.pass().await;
    assert!(l.deliveries().is_empty(), "the ending is not reported again under the earlier run: {:?}", l.deliveries());
    assert!(l.w.clear_task(&task).unwrap());
    assert_eq!(l.w.archive_cleared().await.unwrap(), vec!["Rebuild setup wizard".to_string()]);
}

/// Bug note 2026-11-06T11-57-54 (Toby, 11:57): task threads stopped on approval prompts and Heimdall never said so.
/// T3's list rows carry no request count and a run waiting on an approval still reads "running", so the sweep of
/// sub-agents never looked at a running child's approval; a task T3 showed "waiting" without counting the request
/// was skipped too; and the relay's own listing said "approvals are not listed". Each now reaches Heimdall once.
/// Toby, 14 Dec 18:10: a task's running sub-agent is the task's own, so its approval (and the command it asks about)
/// stays with the task; the relay still finds it when it lists that thread itself, and the task's own wait is said.
#[tokio::test]
async fn an_approval_in_a_running_sub_agent_or_an_uncounted_wait_reaches_heimdall() {
    let l = Lab::new().await;
    let task = l.delegate("Arsenal VM test").await;
    l.with(&task, |t| t["link"] = json!("<t3-thread://v2/env/vm>"));
    l.item(&task, "subagent", "running", "", json!({"title":"Install probe"}));
    // Two running sub-agents, as T3 lists them: one waits on an approval, one only works.
    l.sub_thread("c-ask", "Install probe", &task, "running", json!([]));
    l.with("c-ask", |t| t["approvals"] = json!(1));
    let card = "turn-item:runtime-request:runtime-request%3Aprovider%3AclaudeAgent%3Anative-request%3Atoolu_R%3Ae1";
    l.item("c-ask", "command_execution", "running", "$ rm -rf $VM/disk.img", json!({"itemId":"turn-item:provider:claudeAgent:native-item:toolu_R"}));
    l.item("c-ask", "approval_request", "waiting", "rm -rf $VM/disk.img\nDangerous rm operation on possibly-empty variable path", json!({"itemId":card}));
    l.sub_thread("c-busy", "Survey", &task, "running", json!([]));
    l.pass().await;
    l.pass().await;
    let approvals = |l: &Lab| l.deliveries().into_iter().filter(|(id, _)| id.starts_with("approval:")).collect::<Vec<_>>();
    let got = l.deliveries();
    assert!(!got.iter().any(|(id, t)| id.contains("c-ask") || id.contains("c-busy") || t.contains("Install probe") || t.contains("rm -rf")), "a nested sub-agent's approval stays with its task: {got:?}");
    // The relay's own listing names it, though T3's lists no approvals.
    let listed = l.call("t3_call", json!({"tool":"t3_pending_request","args":{"action":"list","threadId":"c-ask"}})).await.unwrap();
    assert!(listed.contains("Approval waiting (T3 lists no approvals; only Toby can give it, in T3): rm -rf $VM/disk.img"), "{listed}");
    let quiet = l.call("t3_call", json!({"tool":"t3_pending_request","args":{"action":"list","threadId":"c-busy"}})).await.unwrap();
    assert!(!quiet.contains("Approval waiting"), "{quiet}");
    // The task itself: T3 shows it "waiting" but counts nothing. A wait, said once, and named by task_status.
    let run = l.with(&task, |t| t["runs"].as_array().unwrap().last().unwrap()["runId"].as_str().unwrap().to_owned());
    l.set_run(&task, &run, "waiting");
    l.item(&task, "approval_request", "waiting", "", json!({}));
    l.pass().await;
    l.pass().await;
    let got = approvals(&l);
    assert_eq!(got.len(), 1, "the task's own wait only: {got:?}");
    assert!(got.iter().any(|(id, text)| id == &format!("approval:{task}:{run}") && text.contains("`open \"t3code://threads/env/vm\"`")), "{got:?}");
    let status = l.call("task_status", json!({"taskId":task})).await.unwrap();
    assert!(status.contains("waits for Toby's approval in T3 (open it: t3-thread://v2/env/vm)"), "{status}");
    // Each new delegate_task brief carries the steering away from the asks Claude Code keeps (part 2).
    l.w.set_brief_preamble("Rules.");
    l.call("delegate_task", json!({"task":"Fix it.","title":"Fix","target":{"model":"claude-opus-5-5"},"path":l.dir.path()})).await.unwrap();
    let brief = l.calls("t3_thread_launch").last().unwrap()["message"].as_str().unwrap().to_owned();
    assert!(brief.contains("`rm -rf` on literal absolute paths") && brief.contains("`.claude/` settings") && brief.contains("full-access mode"), "{brief}");
}

/// Bug note 2026-11-06T12-26-36 (12:08): five tasks failed one after another on the main Claude account's weekly limit
/// while the second account was at 0%, and nothing moved them; at 12:27 the relay moved them by hand. A task that
/// fails on a usage limit now moves to the account with quota and resumes there ("check what's on disk"), with one
/// quiet notice; a new task goes to that account too; it never loops back onto a spent account, and with the failover
/// off it is reported as before.
#[tokio::test]
async fn a_task_that_hits_a_usage_limit_moves_to_the_account_with_quota_once() {
    use t3::workers::{AccountsHook, ACCOUNTS_OFF};
    use agent::accounts::{AccountQuota, Kind, Window};
    let l = Lab::new().await;
    let now = agent::now_ms();
    let acct = |instance: &str, used: f64| AccountQuota { instance: instance.into(), kind: Kind::Claude, windows: vec![Window { name: "weekly".into(), used_percent: Some(used), resets_at_ms: Some(now + 3 * 86_400_000) }], reached: None, error: None };
    // 12:26's reading: default weekly 100%, ~/.claude-account2 weekly 0%.
    let reading = Arc::new(Mutex::new(Ok(vec![acct("claudeAgent", 100.0), acct("claudeAgent_claude_code_2", 0.0)])));
    let r = reading.clone();
    let hook: AccountsHook = Arc::new(move |_wait| r.lock().unwrap().clone());
    l.w.set_accounts(hook);
    let task = l.delegate("Arsenal VM test").await;
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    l.item(&task, "assistant_message", "completed", "You've hit your weekly limit · resets Nov 9 at 1pm (Europe/Warsaw)", json!({}));
    l.end_run(&task, "failed");
    l.pass().await;
    l.pass().await;
    let configured = l.calls("t3_thread_configure");
    assert_eq!(configured.len(), 1, "{configured:?}");
    // The task keeps its effort on the other account (night review, 6 Nov).
    assert_eq!(configured[0], json!({"threadId":task,"modelSelection":{"instanceId":"claudeAgent_claude_code_2","model":"claude-opus-5-5","options":{"effort":"high"}}}));
    let sends = l.calls("t3_thread_send");
    assert_eq!(sends.len(), 1);
    assert!(sends[0]["message"].as_str().unwrap().starts_with("Your run stopped when the main Claude account hit its weekly limit. Heimdall moved this thread to Claude code 2."), "{}", sends[0]);
    assert!(sends[0]["clientRequestId"].as_str().unwrap().starts_with("heimdall-failover-"));
    let got = l.deliveries();
    assert!(!got.iter().any(|(id, _)| id.starts_with("terminal:")), "the limit is not news, the move is: {got:?}");
    let moved: Vec<_> = got.iter().filter(|(id, _)| id.starts_with("t3-failover:")).collect();
    assert_eq!(moved.len(), 1, "{got:?}");
    assert_eq!(moved[0].1, format!("Task 'Arsenal VM test' ({task}) stopped on the main Claude account's weekly limit; Heimdall moved it to Claude code 2 and resumed it there. Nothing to do."));
    assert_eq!(agent::notice::NoticeKind::classify(&moved[0].0, &moved[0].1), agent::notice::NoticeKind::Context, "quiet: no wake");
    // A new task with no account named starts on the one with quota. (Bug note 2026-11-30T09-43-35: one that names the
    // spent account runs there, as named; `a_named_account_is_always_used_and_a_reroute_reads_fresh_quota`.)
    let started = l.call("delegate_task", json!({"task":"Next.","title":"Promo","target":{"model":"claude-opus-5-5"},"path":l.dir.path()})).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"]["instanceId"], "claudeAgent_claude_code_2", "{started}");
    // The resumed run hits the second account's limit too, while the main one is still spent (the reading is stale):
    // no move back, no loop; the failure is reported with the earlier turn and why it stayed.
    l.item(&task, "assistant_message", "completed", "You've hit your weekly limit · resets Nov 13 at 9am", json!({}));
    l.end_run(&task, "failed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.calls("t3_thread_configure").len(), 1, "never moved twice for one limit");
    let terminal: Vec<_> = l.deliveries().into_iter().filter(|(id, _)| id.starts_with(&format!("terminal:{task}"))).collect();
    assert_eq!(terminal.len(), 1, "{terminal:?}");
    assert!(terminal[0].1.contains("it was not moved again (one move per limit reset)"), "{}", terminal[0].1);
    // Off (Settings::task_failover_off): a limit-failed task is reported as before, nothing moves.
    *reading.lock().unwrap() = Err(ACCOUNTS_OFF.into());
    l.s.second_account.store(false, std::sync::atomic::Ordering::Release);
    let other = l.delegate("Feedback inbox").await;
    l.item(&other, "assistant_message", "completed", "You've hit your weekly limit · resets Nov 9 at 1pm (Europe/Warsaw)", json!({}));
    l.end_run(&other, "failed");
    l.pass().await;
    assert_eq!(l.calls("t3_thread_configure").len(), 1);
    let done: Vec<_> = l.deliveries().into_iter().filter(|(id, _)| id.starts_with(&format!("terminal:{other}"))).collect();
    assert_eq!(done.len(), 1, "{:?}", l.deliveries());
    assert!(!done[0].1.contains("moved"), "{}", done[0].1);
}

/// Bug note 2026-11-08T02-03-49 (01:58:55, 01:59:00): delegate_task named no account, both Claude accounts offered
/// Opus, and it answered MODEL_AMBIGUOUS although the main account was spent until Mon 13:00. Now the account with
/// quota runs it; with both usable the main account (T3's first) is the stable default, still no error.
#[tokio::test]
async fn a_task_with_no_account_named_runs_on_the_one_with_quota() {
    use t3::workers::AccountsHook;
    use agent::accounts::{AccountQuota, Kind, Window};
    let l = Lab::new().await;
    let now = agent::now_ms();
    let acct = |instance: &str, used: f64| AccountQuota { instance: instance.into(), kind: Kind::Claude, windows: vec![Window { name: "weekly".into(), used_percent: Some(used), resets_at_ms: Some(now + 86_400_000) }], reached: None, error: None };
    let reading = Arc::new(Mutex::new(Ok(vec![acct("claudeAgent", 100.0), acct("claudeAgent_claude_code_2", 3.0)])));
    let r = reading.clone();
    let hook: AccountsHook = Arc::new(move |_wait| r.lock().unwrap().clone());
    l.w.set_accounts(hook);
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    let start = |title: &str| json!({"task":"Go.","title":title,"target":{"model":"claude-opus-5-5"},"path":l.dir.path()});
    let started = l.call("delegate_task", start("Clip")).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"]["instanceId"], "claudeAgent_claude_code_2", "{started}");
    // Both with quota: the main account, no MODEL_AMBIGUOUS.
    *reading.lock().unwrap() = Ok(vec![acct("claudeAgent", 40.0), acct("claudeAgent_claude_code_2", 3.0)]);
    l.call("delegate_task", start("Next")).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"]["instanceId"], "claudeAgent");
    // No reading at all (the failover off): T3's first, still no error.
    *reading.lock().unwrap() = Err(t3::workers::ACCOUNTS_OFF.into());
    l.call("delegate_task", start("Third")).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"]["instanceId"], "claudeAgent");
}

/// Night review H1 and H2 (6 Nov): a plan that was dropped without moving (T3 started a queued turn on the spent
/// account first) no longer blocks the real move when that turn fails on the limit too; and a Codex thread's "You've
/// hit your usage limit" is no Claude limit, so nothing tries to move it to a Claude account.
#[tokio::test]
async fn a_dropped_failover_plan_does_not_block_the_move_and_codex_limits_never_move() {
    use t3::workers::AccountsHook;
    use agent::accounts::{AccountQuota, Kind, Window};
    let l = Lab::new().await;
    let now = agent::now_ms();
    let acct = |instance: &str, used: f64| AccountQuota { instance: instance.into(), kind: Kind::Claude, windows: vec![Window { name: "weekly".into(), used_percent: Some(used), resets_at_ms: Some(now + 3 * 86_400_000) }], reached: None, error: None };
    let codex = AccountQuota { instance: "codex".into(), kind: Kind::Codex, windows: vec![], reached: None, error: None };
    let reading = vec![acct("claudeAgent", 100.0), acct("claudeAgent_claude_code_2", 0.0), codex];
    let hook: AccountsHook = Arc::new(move |_wait| Ok(reading.clone()));
    l.w.set_accounts(hook);
    let task = l.delegate("Arsenal VM test").await;
    let other = l.delegate("Feedback inbox").await;
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    let first = l.with(&task, |t| t["runs"][0]["runId"].as_str().unwrap().to_owned());
    // The plan for the first failed run, and then T3 starting the queued steer on the same account before the move.
    rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap().execute(
        "INSERT INTO task_failovers(thread,run,from_instance,to_instance,model,limit_window,at_ms,until_ms,sent_ms) VALUES(?1,?2,'claudeAgent','claudeAgent_claude_code_2','claude-opus-5-5','weekly',?3,?4,NULL)",
        rusqlite::params![task, first, now as i64, (now + 3 * 86_400_000) as i64],
    ).unwrap();
    l.set_run(&task, &first, "failed");
    l.new_run(&task);
    l.pass().await;
    assert!(l.calls("t3_thread_configure").is_empty(), "the plan was dropped: its run is not the task's any more");
    // That turn fails on the limit too: now it moves.
    l.item(&task, "assistant_message", "completed", "You've hit your weekly limit · resets Nov 9 at 1pm (Europe/Warsaw)", json!({}));
    l.end_run(&task, "failed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.calls("t3_thread_configure").len(), 1, "{:?}", l.deliveries());
    assert!(!l.deliveries().iter().any(|(_, text)| text.contains("one move per limit reset")), "{:?}", l.deliveries());
    // A Codex task with Codex's own limit wording: an ordinary failure, no move, no Claude account marked spent.
    l.with(&other, |t| t["provider"] = json!("codex"));
    l.item(&other, "assistant_message", "completed", "You've hit your usage limit. Upgrade to Pro or try again in 3 days.", json!({}));
    l.end_run(&other, "failed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.calls("t3_thread_configure").len(), 1, "the Codex task is not moved");
    let done: Vec<_> = l.deliveries().into_iter().filter(|(id, _)| id.starts_with(&format!("terminal:{other}"))).collect();
    assert_eq!(done.len(), 1, "{:?}", l.deliveries());
    assert!(!done[0].1.contains("moved") && !done[0].1.contains("quota"), "{}", done[0].1);
}

/// Bug note 2026-11-08T06-13-58: two tasks ignored Heimdall's steers (Toby's newer words, 06:02 and 06:07) as text
/// "attached to" their instructions. Every message Heimdall sends carries a mark saying who speaks: into its own task,
/// its orchestrator speaking for Toby; into Toby's other threads, his voice assistant. One mark each, by
/// `t3_thread_send` or through `t3_call`, steer or queue, and a message already marked keeps one. Toby, 14 Dec 22:55:
/// the mark stood first, so T3's steer preview and body opened on it; now the words come first and the mark is one
/// short line at the end.
#[tokio::test]
async fn heimdalls_messages_say_they_come_from_heimdall() {
    let l = Lab::new().await;
    let task = l.delegate("Re-rank the job offers").await;
    l.call("t3_thread_send", json!({"threadId":task,"message":"Toby (06:02): a fresh search is allowed.","mode":"steer"})).await.unwrap();
    l.call("t3_call", json!({"tool":"t3_thread_send","args":{"threadId":task,"message":"Only the newest generation."}})).await.unwrap();
    let marked = format!("Only the newest generation.\n\n{}", t3::workers::steer_mark());
    l.call("t3_thread_send", json!({"threadId":task,"message":marked})).await.unwrap();
    // A message marked before 14 Dec (in front), replayed across the update: still one mark.
    let legacy = "[From Heimdall, the orchestrator that started this task, speaking for Toby] Keep the shortlist.";
    l.call("t3_thread_send", json!({"threadId":task,"message":legacy})).await.unwrap();
    l.toby_thread("t-own", "Toby's research", 1);
    l.call("t3_thread_send", json!({"threadId":"t-own","message":"Status?"})).await.unwrap();
    let sent: Vec<String> = l.calls("t3_thread_send").iter().map(|c| c["message"].as_str().unwrap().to_owned()).collect();
    assert_eq!(sent, [
        format!("Toby (06:02): a fresh search is allowed.\n\n{}", t3::workers::steer_mark()),
        marked.clone(),
        marked,
        legacy.to_owned(),
        format!("Status?\n\n{}", t3::workers::message_mark()),
    ]);
    // The words open every message (T3's preview shows its start), and the mark is said once, at the end.
    for m in &sent {
        if m == legacy { continue; }
        assert!(!m.starts_with("[From Heimdall") && !m.starts_with('\u{2014}'), "{m}");
        assert_eq!(m.matches("Heimdall, ").count(), 1, "{m}");
    }
    assert!(t3::workers::steer_mark().starts_with("\u{2014} Heimdall, for ") && t3::workers::steer_mark().len() < 40);
    assert_eq!(t3::workers::from_heimdall("  ", true), "  ");
    assert_eq!(t3::workers::unmarked(&t3::workers::from_heimdall("Go on.", true)), "Go on.");
    assert_eq!(t3::workers::unmarked("Go on."), "Go on.");
    assert_eq!(t3::workers::unmarked(legacy), "Keep the shortlist.");
    // The user's own words are never cut: a dash line inside them, or one that is not exactly a mark, stays.
    // Only the exact mark for the configured name is a mark (review 14 Dec: "— Heimdall, for review tomorrow").
    let user = agent::identity::user();
    for words in [
        "Ship it.\n\n\u{2014} Heimdall, for review tomorrow".to_owned(),
        "Ship it.\n\n\u{2014} Heimdall, for".to_owned(),
        format!("Ship it.\n\n\u{2014} Heimdall, for {user} and the team"),
        format!("Ship it.\n\n\u{2014} Heimdall, for someone-else-than-{user}"),
        format!("\u{2014} Heimdall, for {user}"),
        format!("Notes:\n\n\u{2014} Heimdall, for {user}\nand more"),
        format!("Quote: \u{2014} Heimdall, for {user}"),
    ] {
        assert!(!t3::workers::is_marked(&words), "{words:?}");
        assert_eq!(t3::workers::unmarked(&words), words, "{words:?}");
        let sent = t3::workers::from_heimdall(&words, true);
        assert_eq!(sent, format!("{words}\n\n{}", t3::workers::steer_mark()), "the literal paragraph stays, the mark follows it");
        assert_eq!(t3::workers::unmarked(&sent), words, "{words:?}");
        // Joined with a later message: the user's paragraph stays where it was, word for word.
        assert_eq!(t3::workers::joined([sent.as_str(), "Next."]), format!("{words}\n\nNext.\n\n{}", t3::workers::steer_mark()));
    }
    // Messages sent as one (a join, held sends) keep one mark, the task's, at the end; plain words stay plain.
    let one = t3::workers::joined([format!("A.\n\n{}", t3::workers::steer_mark()).as_str(), "B.", legacy]);
    assert_eq!(one, format!("A.\n\nB.\n\nKeep the shortlist.\n\n{}", t3::workers::steer_mark()));
    assert_eq!(t3::workers::joined(["A.", "B."]), "A.\n\nB.");
    // The task rules every task gets say what the mark means, in both editions.
    let rules = include_str!("../../agent/prompt/worker.md");
    let rules = agent::identity::template(rules, &agent::identity::current()).split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(rules.contains(&format!("ends with the line `{}` comes from Heimdall, the orchestrator that started this task", t3::workers::steer_mark())), "{rules}");
}

// ---- Lane S (night 10–11 Nov): sends that always land, tasks that close themselves, a default target. ----

/// Bug note 2026-11-10T09-03-14: a steer into a thread with no running turn failed, three times on 10 Nov with
/// "unarchiving it failed too … is not archived", and the relay retried each with `auto`. The three shapes the relay
/// met (a finished task, an idle one, an archived one) all land as a new turn in one call; Toby's archived thread
/// keeps T3's refusal.
#[tokio::test]
async fn a_send_always_lands_on_a_finished_idle_or_archived_task() {
    let l = Lab::new().await;
    let finished = l.delegate("Finished task").await;
    l.item(&finished, "assistant_message", "completed", "Done.", json!({}));
    l.end_run(&finished, "completed");
    let idle = l.delegate("Idle task").await;
    l.end_run(&idle, "interrupted");
    let archived = l.delegate("Archived task").await;
    l.end_run(&archived, "completed");
    l.with(&archived, |t| t["archived"] = json!(true));
    for (n, id) in [&finished, &idle, &archived].into_iter().enumerate() {
        let sent = l.call("t3_thread_send", json!({"threadId":id,"message":format!("Steer {n}"),"mode":"steer"})).await.unwrap_or_else(|e| panic!("{id}: {e}"));
        assert!(sent.starts_with(&format!("Sent to thread {id} (started")), "{id}: {sent}");
        assert!(!sent.contains("unarchiv"), "{sent}");
    }
    assert_eq!(l.calls("t3_thread_organize").iter().filter(|c| c["action"] == "unarchive").map(|c| c["threadId"].clone()).collect::<Vec<_>>(), vec![json!(archived)]);
    // Each refused steer went again once, as a new turn under its own retry key.
    let sends = l.calls("t3_thread_send");
    assert_eq!(sends.len(), 6, "{sends:?}");
    assert!(sends.iter().skip(1).step_by(2).all(|s| s["mode"] == "auto"), "{sends:?}");
    // The same through t3_call, the relay's other way in.
    l.end_run(&idle, "completed");
    let sent = l.call("t3_call", json!({"tool":"t3_thread_send","args":{"threadId":idle,"message":"Again","mode":"steer"}})).await.unwrap();
    assert!(sent.starts_with(&format!("Sent to thread {idle} (started")), "{sent}");
    // A running turn is still steered, not restarted.
    let sent = l.call("t3_thread_send", json!({"threadId":idle,"message":"More","mode":"steer"})).await.unwrap();
    assert!(sent.starts_with(&format!("Sent to thread {idle} (steered")), "{sent}");
    // Toby's own archived thread is not Heimdall's to unarchive.
    l.toby_thread("toby", "Toby's research", 1);
    l.with("toby", |t| t["archived"] = json!(true));
    let e = l.call("t3_thread_send", json!({"threadId":"toby","message":"Carry on.","mode":"steer"})).await.unwrap_err().to_string();
    assert!(e.contains("is archived") && !e.contains("unarchiving"), "{e}");
    // Review 1111 S4: nor is his idle thread Heimdall's to start a turn in; T3's refusal says how to do it on purpose.
    l.toby_thread("toby-idle", "Toby's notes", 1);
    let before = l.calls("t3_thread_send").len();
    let e = l.call("t3_thread_send", json!({"threadId":"toby-idle","message":"Carry on.","mode":"steer"})).await.unwrap_err().to_string();
    assert!(e.starts_with("T3_TOOL_FAILED") && e.contains("no running turn") && e.contains("ask Toby first"), "{e}");
    assert_eq!(l.calls("t3_thread_send").len(), before + 1, "no retry as a new turn");
    let sent = l.call("t3_thread_send", json!({"threadId":"toby-idle","message":"Carry on.","mode":"auto"})).await.unwrap();
    assert!(sent.starts_with("Sent to thread toby-idle (started"), "{sent}");
}

/// Review 1111 S5, and Toby, 22 Nov 20:51 (no click to archive his threads): archiving his thread that is already
/// archived is a plain answer, with no card.
#[tokio::test]
async fn archiving_an_already_archived_thread_of_tobys_is_a_plain_answer_without_a_card() {
    let l = Lab::new().await;
    l.toby_thread("toby-old", "Toby's old notes", 1);
    l.with("toby-old", |t| t["archived"] = json!(true));
    let call = json!({"tool":"t3_thread_organize","args":{"threadId":"toby-old","action":"archive"}});
    assert_eq!(l.call("t3_call", call).await.unwrap(), "Thread toby-old is already archived; nothing to do.");
}

/// Proposal 1 (tool calls, 10 Nov): the relay closed 254 of 363 delivered tasks with task_cancel. A task whose run
/// completed with nothing open is archived as its final notice goes out (unsaid: the prompt's rule); a failed run or an
/// open question keeps it open; a message to it reopens it.
#[tokio::test]
async fn a_finished_task_closes_itself_with_its_notice_unless_something_is_open() {
    let l = Lab::new().await;
    let done = l.delegate("Report").await;
    l.item(&done, "assistant_message", "completed", "Report written.", json!({}));
    l.end_run(&done, "completed");
    let failed = l.delegate("Broken build").await;
    l.item(&failed, "assistant_message", "completed", "The build failed.", json!({}));
    l.end_run(&failed, "failed");
    l.pass().await;
    let got = l.deliveries();
    let notice = got.iter().find(|d| d.1.contains("Report written.")).unwrap_or_else(|| panic!("{got:?}")).1.clone();
    assert!(notice.ends_with("Report written."), "its close is not said: the prompt states it once (bug note 2026-11-21T20-25-31): {notice}");
    let failed_notice = got.iter().find(|d| d.1.contains("The build failed.")).unwrap().1.clone();
    assert!(!closed(&l, &failed), "{failed_notice}");
    assert_eq!(l.calls("t3_thread_organize"), vec![json!({"threadId":done,"action":"archive"})]);
    let status = l.call("task_status", json!({})).await.unwrap();
    assert!(!status.contains(&done) && status.contains(&failed), "{status}");
    // Reopened by a message, followed again, and closed again at its next result.
    let sent = l.call("t3_thread_send", json!({"threadId":done,"message":"Add the chart."})).await.unwrap();
    assert!(sent.starts_with(&format!("Sent to thread {done} (started")), "{sent}");
    l.item(&done, "assistant_message", "completed", "Chart added.", json!({}));
    l.end_run(&done, "completed");
    l.pass().await;
    assert!(l.deliveries().iter().any(|d| d.1.contains("Chart added.")), "{:?}", l.deliveries());
    assert_eq!(l.calls("t3_thread_organize").last(), Some(&json!({"threadId":done,"action":"archive"})), "closed again");
    // task_cancel on a closed task still answers plainly.
    assert_eq!(l.call("task_cancel", json!({"taskId":done})).await.unwrap(), "Archived 'Report'.");
    // An open question in T3 keeps it open.
    let asks = l.delegate("Asks first").await;
    l.item(&asks, "assistant_message", "completed", "Which engine first?", json!({}));
    l.with(&asks, |t| t["pending"] = json!(["req-1"]));
    l.end_run(&asks, "completed");
    l.pass().await;
    assert!(!l.calls("t3_thread_organize").iter().any(|c| c["threadId"] == json!(asks) && c["action"] == "archive"));
}

/// Review 1111 S1: Vault workers put their question for Toby in the final reply, not as a T3 question, so T3 shows
/// nothing open. A reply ending in a question, one putting a decision to Toby, and one reporting a staged build keep
/// the task open (archiving it would remove its build before he answers); a plain done reply still closes it.
#[tokio::test]
async fn a_finished_task_whose_reply_waits_on_toby_stays_open() {
    let l = Lab::new().await;
    let waits = [
        ("Asks", "Built and checked the menu.\n\nInstall it?"),
        ("Decision", "Fixed the parser.\n\nShould I also rewrite the importer. Default: no."),
        ("Staged", "Staged the build at ~/Applications/.Heimdall.app.stage; the check passed.\n\nThat is all."),
    ];
    let mut open = vec![];
    for (title, reply) in waits {
        let t = l.delegate(title).await;
        l.item(&t, "assistant_message", "completed", reply, json!({}));
        l.end_run(&t, "completed");
        open.push(t);
    }
    let done = l.delegate("Plain").await;
    l.item(&done, "assistant_message", "completed", "Report written. Nothing needs Toby.", json!({}));
    l.end_run(&done, "completed");
    l.pass().await;
    let got = l.deliveries();
    for (title, _) in waits {
        let n = got.iter().find(|d| d.1.contains(&format!("'{title}'"))).unwrap_or_else(|| panic!("{title}: {got:?}"));
        assert!(open.iter().all(|t| !closed(&l, t)), "{}", n.1);
        assert!(n.1.ends_with("It stays open: its reply waits on Toby."), "the unusual case is said: {}", n.1);
    }
    assert!(!got.iter().any(|d| d.1.contains("Report written.") && d.1.contains("stays open")), "{got:?}");
    assert!(got.iter().any(|d| d.1.contains("Report written.")) && closed(&l, &done), "{got:?}");
    assert_eq!(l.calls("t3_thread_organize"), vec![json!({"threadId":done,"action":"archive"})]);
    let status = l.call("task_status", json!({})).await.unwrap();
    assert!(open.iter().all(|t| status.contains(t.as_str())), "{status}");
    // Merged review N8: their results were reported, and a restart still names them: they wait on his answer.
    let notice = l.w.restart_notice(true).unwrap().expect("tasks waiting on him are news");
    for t in &open {
        let line = notice.lines().find(|x| x.contains(t.as_str())).unwrap_or_else(|| panic!("{t}: {notice}"));
        assert!(line.contains("It stays open: its reply waits on Toby."), "{line}");
    }
    assert!(!notice.contains(done.as_str()), "{notice}");
}

/// Bug note 2026-11-12T00-19-55: the night pass integrator ended a turn at 23:04 waiting on a lane it had started
/// with T3's own delegate_task; the self-close archived it, T3 disposed of the lane's completion at 00:01 because
/// its parent was archived, and the pass stood still for 75 minutes. A task with a live delegated child stays open
/// (its notice says why), a cleared island does not archive it either, and once T3 wakes it after the child finished,
/// that turn's result closes it as usual.
#[tokio::test]
async fn a_finished_task_with_a_live_delegated_child_is_not_closed_or_archived() {
    let l = Lab::new().await;
    let parent = l.delegate("Night pass").await;
    let lane = "thread:delegated-task:command%3Amcp%3Aint%3Adelegate-task%3Alane-k";
    l.sub_thread(lane, "Lane K: secret audit", &parent, "running", json!([]));
    // A finished delegated child and one of another parent hold nothing.
    l.sub_thread("thread:delegated-task:done", "Lane J", &parent, "completed", json!([]));
    l.sub_thread("thread:delegated-task:other", "Other lane", "someone-else", "running", json!([]));
    l.item(&parent, "assistant_message", "completed", "Check passed. Waiting on lane K.", json!({}));
    l.end_run(&parent, "completed");
    l.pass().await;
    let got = l.deliveries();
    let notice = got.iter().find(|d| d.1.contains("Waiting on lane K.")).unwrap_or_else(|| panic!("{got:?}")).1.clone();
    assert!(!closed(&l, &parent), "{notice}");
    assert!(notice.contains("delegated task 'Lane K: secret audit' still runs"), "{notice}");
    assert!(!notice.contains("Lane J") && !notice.contains("Other lane"), "{notice}");
    assert!(l.calls("t3_thread_organize").is_empty(), "{:?}", l.calls("t3_thread_organize"));
    // Toby clearing its island archives it only once the child is done.
    assert!(l.w.clear_task(&parent).unwrap());
    assert!(l.w.archive_cleared().await.unwrap().is_empty());
    assert!(l.calls("t3_thread_organize").is_empty());
    assert!(l.call("task_status", json!({})).await.unwrap().contains(&parent));
    // The lane finishes; T3 wakes the parent with its result (a new turn); that turn's result closes it.
    l.set_run(lane, &format!("run:{lane}:1"), "completed");
    l.new_run(&parent);
    l.item(&parent, "assistant_message", "completed", "Lane K merged. The pass is done.", json!({}));
    l.end_run(&parent, "completed");
    l.pass().await;
    let got = l.deliveries();
    let last = got.iter().find(|d| d.1.contains("Lane K merged.")).unwrap_or_else(|| panic!("{got:?}")).1.clone();
    assert!(closed(&l, &parent), "{last}");
    assert_eq!(l.calls("t3_thread_organize"), vec![json!({"threadId":parent,"action":"archive"})]);
    // A child in another project counts too; one that ends without waking its parent (cancelled) leaves no task open
    // for good: once it is done and the thread has been quiet a while, a pass archives the kept task.
    let other = l.delegate("Second pass").await;
    let lane = "thread:delegated-task:command%3Amcp%3Aint%3Adelegate-task%3Alane-m";
    l.sub_thread(lane, "Lane M", &other, "running", json!([]));
    l.with(lane, |t| t["projectId"] = json!("p-scratch"));
    l.item(&other, "assistant_message", "completed", "Waiting on lane M.", json!({}));
    l.end_run(&other, "completed");
    l.pass().await;
    let got = l.deliveries();
    let notice = got.iter().find(|d| d.1.contains("Waiting on lane M.")).unwrap_or_else(|| panic!("{got:?}")).1.clone();
    assert!(notice.contains("delegated task 'Lane M' still runs") && !closed(&l, &other), "{notice}");
    l.set_run(lane, &format!("run:{lane}:1"), "cancelled");
    assert!(l.w.archive_cleared().await.unwrap().is_empty(), "not while its thread changed just now");
    l.with(&other, |t| t["updatedAt"] = json!(iso(-300)));
    assert_eq!(l.w.archive_cleared().await.unwrap(), vec!["Second pass".to_string()]);
    assert_eq!(l.calls("t3_thread_organize").last().unwrap(), &json!({"threadId":other,"action":"archive"}));
}

/// Bug note 2026-12-09T22-56-58: watchers a task left running died when Heimdall closed it, since archiving ends the
/// thread's Claude session and T3 stops its daemons. A task whose quiet watcher (sleeping, writing nothing) is alive
/// by its process stays open, its notice says why, and its island counts it; a pass closes it once the watcher exits.
/// One whose watcher passes 24 hours from its start closes anyway, and the relay is told. A task with none closes as
/// before.
#[tokio::test]
async fn a_finished_task_stays_open_while_a_watcher_it_left_running_lives() {
    use std::collections::HashMap;
    use t3::watchers::{Watcher, WATCHER_CAP_MS};
    let l = Lab::new().await;
    let procs: Arc<Mutex<HashMap<String, Vec<Watcher>>>> = Arc::default();
    let p = procs.clone();
    l.w.set_watchers(Arc::new(move |t: &str| p.lock().unwrap().get(t).cloned().unwrap_or_default()));
    let now = agent::now_ms();
    let quiet = |pid: u32, age_ms: u64| Watcher { pid, start_ms: now - age_ms, name: "python3".into(), app: None };
    let plain = l.delegate("Plain").await;
    l.item(&plain, "assistant_message", "completed", "Report written.", json!({}));
    l.end_run(&plain, "completed");
    let colab = l.delegate("Colab run").await;
    procs.lock().unwrap().insert(colab.clone(), vec![quiet(4242, 60_000)]);
    l.item(&colab, "assistant_message", "completed", "Training started; the watcher releases the session at the end.", json!({}));
    l.end_run(&colab, "completed");
    l.pass().await;
    let got = l.deliveries();
    let notice = got.iter().find(|d| d.1.contains("Training started")).unwrap_or_else(|| panic!("{got:?}")).1.clone();
    assert!(notice.contains("watcher it left running still runs (pid 4242 (python3))"), "{notice}");
    assert!(!closed(&l, &colab) && closed(&l, &plain), "{:?}", l.calls("t3_thread_organize"));
    assert_eq!(l.w.background_work(&colab).unwrap(), 1, "its island counts the watcher");
    // Passes go by, the thread quiet, the watcher still alive: still open.
    l.with(&colab, |t| t["updatedAt"] = json!(iso(-300)));
    l.pass().await;
    assert!(l.w.archive_cleared().await.unwrap().is_empty());
    assert!(!closed(&l, &colab));
    // The watcher exits: the next pass closes the task, nothing more is said.
    procs.lock().unwrap().clear();
    let before = l.deliveries().len();
    l.pass().await;
    assert!(closed(&l, &colab), "{:?}", l.calls("t3_thread_organize"));
    assert_eq!(l.w.background_work(&colab).unwrap(), 0);
    assert_eq!(l.deliveries().len(), before, "{:?}", l.deliveries());
    // A watcher that outlives 24 hours holds its task no longer: it closes and the relay hears it once.
    let long = l.delegate("Long soak").await;
    procs.lock().unwrap().insert(long.clone(), vec![quiet(5151, 60_000)]);
    l.item(&long, "assistant_message", "completed", "Soak running under its watcher.", json!({}));
    l.end_run(&long, "completed");
    l.pass().await;
    assert!(!closed(&l, &long));
    l.with(&long, |t| t["updatedAt"] = json!(iso(-300)));
    procs.lock().unwrap().insert(long.clone(), vec![quiet(5151, WATCHER_CAP_MS + 1_000)]);
    assert_eq!(l.w.background_work(&long).unwrap(), 0, "past 24 hours its island no longer runs on it");
    l.pass().await;
    assert!(closed(&l, &long), "{:?}", l.calls("t3_thread_organize"));
    let told: Vec<_> = l.deliveries().into_iter().filter(|d| d.1.contains("outlived its 24 hours")).collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].1.contains("'Long soak'") && told[0].1.contains("pid 5151 (python3)"), "{told:?}");
    l.pass().await;
    assert_eq!(l.deliveries().iter().filter(|d| d.1.contains("outlived its 24 hours")).count(), 1, "said once");
}

/// Bug note 2026-12-15T00-24-48, replayed from "Open Steam Wine" (mcp:ddb02600, 14 Dec): the task opened Steam under
/// Wine and finished at 22:43; the Wine server and Steam carried its thread id, counted as its watchers, its notice
/// said it waited on them, and its job island read running for 1 h 43 min. An app a task opened is no work of it: the
/// notice says it is done and only stays open in T3 so the app keeps running, its island counts nothing, the task is
/// never closed under the app (not even past the watchers' 24 hours, nothing said), and closes once the app quits. A
/// real watcher beside an app still holds the task as before.
#[tokio::test]
async fn an_app_a_task_opened_is_no_work_of_it_and_is_never_closed_under() {
    use std::collections::HashMap;
    use t3::watchers::{Watcher, WATCHER_CAP_MS};
    let l = Lab::new().await;
    let procs: Arc<Mutex<HashMap<String, Vec<Watcher>>>> = Arc::default();
    let p = procs.clone();
    l.w.set_watchers(Arc::new(move |t: &str| p.lock().unwrap().get(t).cloned().unwrap_or_default()));
    let now = agent::now_ms();
    let steam = |pid: u32, name: &str, age_ms: u64| Watcher { pid, start_ms: now - age_ms, name: name.into(), app: Some("Steam".into()) };
    let task = l.delegate("Open Steam Wine").await;
    procs.lock().unwrap().insert(task.clone(), vec![steam(55764, "wineserver", 60_000), steam(55797, "wine", 60_000)]);
    l.item(&task, "assistant_message", "completed", "Done: the Wine Steam client is running and logged in as Toby.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    let notice = &got[0].1;
    assert!(notice.contains("Done: the Wine Steam client is running") && notice.contains("only stays open in T3 while Steam, which it opened, is still running"), "{notice}");
    assert!(!notice.contains("watcher") && !notice.contains("background work"), "{notice}");
    assert!(!closed(&l, &task), "closing it would quit Steam: {:?}", l.calls("t3_thread_organize"));
    assert_eq!(l.w.background_work(&task).unwrap(), 0, "its island counts no work");
    assert!(l.w.watchers_of(&task).0.is_empty() && l.w.apps_of(&task).len() == 2);
    // Quiet passes, Steam still open, even past 24 hours: still open, nothing said, nothing archived.
    l.with(&task, |t| t["updatedAt"] = json!(iso(-300)));
    procs.lock().unwrap().insert(task.clone(), vec![steam(55764, "wineserver", WATCHER_CAP_MS + 60_000)]);
    l.pass().await;
    assert!(l.w.archive_cleared().await.unwrap().is_empty());
    assert!(!closed(&l, &task));
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    // Toby quits Steam: the next pass closes the task, quietly.
    procs.lock().unwrap().clear();
    l.pass().await;
    assert!(closed(&l, &task), "{:?}", l.calls("t3_thread_organize"));
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    // A real watcher beside an app still holds its task and is named as before; the app is not.
    let soak = l.delegate("Soak beside Preview").await;
    let job = Watcher { pid: 4242, start_ms: now - 60_000, name: "python3".into(), app: None };
    procs.lock().unwrap().insert(soak.clone(), vec![job, Watcher { pid: 777, start_ms: now - 60_000, name: "Preview".into(), app: Some("Preview".into()) }]);
    l.item(&soak, "assistant_message", "completed", "Soak running under its watcher; the chart is open in Preview.", json!({}));
    l.end_run(&soak, "completed");
    l.pass().await;
    let notice = l.deliveries().into_iter().find(|d| d.1.contains("Soak running")).unwrap().1;
    assert!(notice.contains("watcher it left running still runs (pid 4242 (python3))") && !notice.contains("Preview, which it opened"), "{notice}");
    assert_eq!(l.w.background_work(&soak).unwrap(), 1, "only the watcher is work");
}

/// Proposal 5: delegate_task with no target starts Claude Opus 5.5 at medium effort on the account with quota left.
/// Personal edition only: the public edition takes the user's own providers (below).
#[cfg(not(feature = "public"))]
#[tokio::test]
async fn delegate_task_without_a_target_starts_opus_medium_on_the_account_with_quota() {
    use t3::workers::AccountsHook;
    use agent::accounts::{AccountQuota, Kind, Window};
    let l = Lab::new().await;
    let now = agent::now_ms();
    let acct = move |instance: &str, used: f64| AccountQuota { instance: instance.into(), kind: Kind::Claude, windows: vec![Window { name: "weekly".into(), used_percent: Some(used), resets_at_ms: Some(now + 86_400_000) }], reached: None, error: None };
    let hook: AccountsHook = Arc::new(move |_wait| Ok(vec![acct("claudeAgent", 100.0), acct("claudeAgent_claude_code_2", 3.0)]));
    l.w.set_accounts(hook);
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    let started = l.call("delegate_task", json!({"task":"Go.","title":"Plain","path":l.dir.path()})).await.unwrap();
    let launch = l.calls("t3_thread_launch").last().unwrap().clone();
    assert_eq!(launch["modelSelection"], json!({"instanceId":"claudeAgent_claude_code_2","model":"claude-opus-5-5","options":{"effort":"medium"}}), "{started}");
    assert_eq!(launch["runtimeMode"], "full-access");
    // An effort alone keeps the default model; a named model keeps its own options.
    l.call("delegate_task", json!({"task":"Go.","title":"Deep","target":{"options":{"effort":"high"}},"path":l.dir.path()})).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"]["options"], json!({"effort":"high"}));
    assert_eq!(t3::workers::default_target(&json!({"model":"claude-haiku-5-5"})), json!({"model":"claude-haiku-5-5"}));
}

/// The public edition's task default names no vendor: without a target model, the user's own T3 providers decide
/// (`workers::catalog_default`): the model T3 says the caller runs, else the first usable provider's default or first
/// model; disabled providers and those without full access never; target.providerInstanceId narrows it.
#[test]
fn the_task_default_comes_from_the_providers_t3_lists() {
    use t3::workers::catalog_default;
    let caps = capabilities_one();
    assert_eq!(catalog_default(&caps, None), Some(("claudeAgent".into(), "claude-haiku-5-5".into())), "the first usable provider's first model");
    assert_eq!(catalog_default(&caps, Some("codex")), Some(("codex".into(), "gpt-6-luna".into())));
    assert_eq!(catalog_default(&caps, Some("cursor")), None, "a disabled provider is never the default");
    let mut marked = caps.clone();
    marked["providers"][0]["models"][1]["isDefault"] = json!(true);
    assert_eq!(catalog_default(&marked, None), Some(("claudeAgent".into(), "claude-opus-5-5".into())), "T3's default model wins");
    let mut inherited = caps.clone();
    inherited["inheritedProviderInstanceId"] = json!("codex");
    inherited["inheritedModel"] = json!("gpt-6-luna");
    assert_eq!(catalog_default(&inherited, None), Some(("codex".into(), "gpt-6-luna".into())), "the model T3 says the caller runs");
    inherited["inheritedModel"] = json!("gone-model");
    assert_eq!(catalog_default(&inherited, None), Some(("claudeAgent".into(), "claude-haiku-5-5".into())), "an unlisted inherited model is skipped");
    let only_grok = json!({"providers":[
        {"providerInstanceId":"grok","driverKind":"grok","runtimeModes":["approval-required"],"constraints":[],"models":[{"id":"grok-4.7"}]},
        {"providerInstanceId":"local","driverKind":"pi","runtimeModes":["full-access"],"constraints":[],"models":[{"id":"default"}]}]});
    assert_eq!(catalog_default(&only_grok, None), Some(("local".into(), "default".into())), "no full access, no default");
    assert_eq!(catalog_default(&json!({"providers":[]}), None), None);
}

/// The public edition: delegate_task with no target starts the user's own provider's model with that model's own
/// default options (no effort forced), and says so; it never falls back to a named vendor.
#[cfg(feature = "public")]
#[tokio::test]
async fn the_public_edition_s_task_default_is_the_user_s_provider() {
    let l = Lab::new().await;
    let started = l.call("delegate_task", json!({"task":"Go.","title":"Plain","path":l.dir.path()})).await.unwrap();
    let launch = l.calls("t3_thread_launch").last().unwrap().clone();
    assert_eq!(launch["modelSelection"], json!({"instanceId":"claudeAgent","model":"claude-haiku-5-5"}), "{started}");
    assert!(started.contains("(claude-haiku-5-5)"), "{started}");
    // An effort alone is kept on the picked model; a provider alone narrows the pick.
    l.call("delegate_task", json!({"task":"Go.","title":"Deep","target":{"options":{"effort":"high"}},"path":l.dir.path()})).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"], json!({"instanceId":"claudeAgent","model":"claude-haiku-5-5","options":{"effort":"high"}}));
    l.call("delegate_task", json!({"task":"Go.","title":"Other","target":{"providerInstanceId":"codex"},"path":l.dir.path()})).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"], json!({"instanceId":"codex","model":"gpt-6-luna"}));
    assert_eq!(t3::workers::default_target(&json!(null)), json!({}), "no vendor is filled in");
}

/// T3_call's archive failures (3 and 4 Nov): unarchiving a thread that is not archived is not a failure.
#[tokio::test]
async fn unarchiving_a_thread_that_is_not_archived_is_not_a_failure() {
    let l = Lab::new().await;
    let t = l.delegate("Live task").await;
    let out = l.call("t3_call", json!({"tool":"t3_thread_organize","args":{"threadId":t,"action":"unarchive"}})).await.unwrap();
    assert_eq!(out, format!("Thread {t} is already unarchived; nothing to do."));
}
// ---- end lane S ----

// ---- crewmates (Toby, 14 Nov 17:09–17:13; crates/t3/src/crew.rs) ----
impl Lab {
    /// The crew layer on this lab's workers, its store where the app keeps it (`<data>/agent/crew.sqlite`), with no
    /// waiting: a sub-job wake goes on the pass after the work ended, and every pass looks at each thread.
    fn crew(&self) -> Arc<t3::crew::Crew> {
        let crew = t3::crew::Crew::open(&self.dir.path().join("agent/crew.sqlite"), &self.w).unwrap();
        crew.set_timing(0, 0);
        // As the app does: a crewmate without a folder works in Heimdall's home folder.
        self.w.set_default_folder(self.dir.path());
        crew
    }
    async fn crew_pass(&self, crew: &t3::crew::Crew) {
        crew.pass(&self.p()).await.unwrap();
    }
    /// The thread a crew_add or crew_tell started, from its answer.
    fn crew_thread(&self, name: &str) -> String {
        self.w.crew().unwrap().store.get(name).unwrap().unwrap().thread.unwrap()
    }
    fn reply(&self, thread: &str, text: &str, status: &str) {
        self.item(thread, "assistant_message", "completed", text, json!({}));
        self.end_run(thread, status);
    }
    fn sent_to(&self, thread: &str) -> Vec<String> {
        self.calls("t3_thread_send").into_iter().filter(|c| c["threadId"] == thread).map(|c| c["message"].as_str().unwrap().to_owned()).collect()
    }
}

/// A crewmate is created by the agent in one call, its first message starts its thread with its standing intro, its
/// result comes back as a notice like a task's, and its thread never closes itself.
#[tokio::test]
async fn a_crewmate_is_created_told_and_never_closed() {
    let l = Lab::new().await;
    let crew = l.crew();
    let added = l.call("crew_add", json!({"name":"Hub","role":"runs the social hub","folder":l.dir.path(),"brief":"/nonexistent/WORKER.md","message":"Check the approval queue."})).await.unwrap();
    assert!(added.starts_with("Crewmate Hub added: runs the social hub · claude-opus-5-5 medium"), "{added}");
    assert!(added.contains("Told Hub: started its thread"), "{added}");
    let launch = l.calls("t3_thread_launch").pop().unwrap();
    assert!(launch["title"].as_str().unwrap().starts_with("Crew · Hub [heimdall:"), "{launch}");
    let brief = launch["message"].as_str().unwrap();
    assert!(brief.contains("You are Hub, one of") && brief.contains("Your role: runs the social hub"), "{brief}");
    assert!(brief.contains("/nonexistent/WORKER.md; it does not exist yet. Write it"), "{brief}");
    assert!(brief.contains("Never address") && brief.ends_with("The message:\nCheck the approval queue."), "{brief}");
    assert_eq!(launch["modelSelection"]["options"]["effort"], "medium");
    let thread = l.crew_thread("Hub");
    l.reply(&thread, "Queue checked: three drafts wait. Nothing needs Toby.", "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    let got = l.deliveries();
    let notice = got.iter().find(|d| d.0.starts_with(&format!("terminal:{thread}"))).unwrap_or_else(|| panic!("{got:?}"));
    assert!(notice.1.contains("Queue checked") && !closed(&l, &thread), "{}", notice.1);
    assert!(l.calls("t3_thread_organize").is_empty(), "a crewmate's thread is never archived by itself");
    // The thread's island closing does not archive it either.
    assert!(l.w.clear_task(&thread).unwrap());
    assert!(l.w.archive_cleared().await.unwrap().is_empty());
    let status = l.call("crew_status", json!({"name":"Hub"})).await.unwrap();
    // MCP audit (f): its latest reply first, then the record.
    assert!(status.starts_with("Latest reply (") && status.contains(" · completed):\nQueue checked: three drafts wait. Nothing needs Toby.\n\nHub · idle · runs the social hub"), "{status}");
    assert!(status.contains("from Heimdall: Check the approval queue.") && status.contains("result: completed: Queue checked"), "{status}");
    // The same name twice is refused; a second message goes into the same thread.
    assert!(l.call("crew_add", json!({"name":"hub","role":"x"})).await.unwrap_err().to_string().starts_with("CREW_EXISTS"));
    let told = l.call("crew_tell", json!({"name":"hub","message":"Post the first draft."})).await.unwrap();
    assert_eq!(told, "Told Hub: started a turn in its thread. Its result arrives as a notice.");
    assert_eq!(l.calls("t3_thread_launch").len(), 1);
}

#[tokio::test]
async fn crew_tell_replays_only_the_same_assignment() {
    let l = Lab::new().await;
    let _crew = l.crew();
    for name in ["Phone", "Mac"] {
        l.call("crew_add", json!({"name":name,"role":"release"})).await.unwrap();
    }
    let p = l.p();
    let tell = |name: &str, message: &str, op: &'static str| {
        l.w.execute("crew_tell", json!({"name":name,"message":message}), op, &p)
    };
    let (phone, mac) = tokio::join!(tell("Phone", "one", "a"), tell("Mac", "two", "b"));
    let phone = phone.unwrap();
    assert!(phone.starts_with("Told Phone:"));
    assert!(mac.unwrap().starts_with("Told Mac:"));
    assert_eq!(tell("phone", " one ", "a").await.unwrap(), phone);
    for (name, message) in [("Mac", "one"), ("Phone", "two")] {
        assert!(tell(name, message, "a").await.unwrap_err().to_string().contains("CREW_ACTION_CONFLICT"));
    }
    assert_eq!(l.calls("t3_thread_launch").len(), 2);
    assert!(l.calls("t3_thread_send").is_empty());
}

/// MCP audit (f): `crew_status {name}` leads with the latest reply, cut at 4,000 characters with how to read on;
/// `replies` gives the last few, newest first.
#[tokio::test]
async fn crew_status_leads_with_the_latest_replies_cut_short() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Hub","role":"runs the social hub","message":"Check the queue."})).await.unwrap();
    let thread = l.crew_thread("Hub");
    l.reply(&thread, "First result.", "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    l.call("crew_tell", json!({"name":"Hub","message":"Write the long report."})).await.unwrap();
    let long = "ż".repeat(5000);
    l.reply(&thread, &long, "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    let one = l.call("crew_status", json!({"name":"Hub"})).await.unwrap();
    let (latest, rest) = one.split_once("\n… cut at 4,000 characters; read on: ").unwrap_or_else(|| panic!("{one}"));
    assert!(latest.starts_with("Latest reply (") && latest.ends_with(&"ż".repeat(4000)) && !latest.contains(&"ż".repeat(4001)), "{latest}");
    assert!(rest.starts_with(&format!("t3_thread_read {{threadId: \"{thread}\"}}\n\nHub · ")), "{rest}");
    assert!(!one.contains("Earlier reply"), "one reply by default: {one}");
    let two = l.call("crew_status", json!({"name":"Hub","replies":2})).await.unwrap();
    let earlier = two.find("Earlier reply (").unwrap_or_else(|| panic!("{two}"));
    assert!(two.find("Latest reply (").unwrap() < earlier && two[earlier..].contains("completed):\nFirst result.\n\nHub · "), "{two}");
}

/// Toby, 17:13: nothing reaches a crewmate except through Heimdall's crew layer. The agent's own T3 tools refuse to
/// send into, stop, archive or reconfigure a crew thread; reading it stays free.
#[tokio::test]
async fn a_crew_thread_is_reached_only_through_the_crew() {
    let l = Lab::new().await;
    let _crew = l.crew();
    l.call("crew_add", json!({"name":"Trainer","role":"runs the training queue","message":"Start."})).await.unwrap();
    let thread = l.crew_thread("Trainer");
    let sends = l.calls("t3_thread_send").len();
    for (tool, args) in [
        ("t3_thread_send", json!({"threadId":thread,"message":"psst"})),
        ("task_cancel", json!({"taskId":thread})),
        ("t3_call", json!({"tool":"t3_thread_send","args":{"threadId":thread,"message":"psst"}})),
        ("t3_call", json!({"tool":"t3_thread_organize","args":{"threadId":thread,"action":"archive"}})),
        ("t3_call", json!({"tool":"t3_thread_interrupt","args":{"threadId":thread}})),
        ("t3_call", json!({"tool":"t3_thread_configure","args":{"threadId":thread,"modelSelection":{}}})),
        ("t3_call", json!({"tool":"t3_thread_organize","args":{"action":"archive"},"threads":["other",thread]})),
    ] {
        let e = l.call(tool, args.clone()).await.unwrap_err().to_string();
        assert!(e.starts_with(&format!("CREW_THREAD: {thread} is crewmate Trainer's thread")), "{tool} {args}: {e}");
    }
    assert_eq!(l.calls("t3_thread_send").len(), sends, "nothing was sent");
    assert!(l.calls("t3_thread_organize").is_empty() && l.calls("t3_thread_interrupt").is_empty());
    assert!(l.call("t3_thread_read", json!({"threadId":thread})).await.is_ok());
    assert!(l.call("t3_call", json!({"tool":"t3_queue","args":{"threadId":thread,"action":"list"}})).await.is_ok());
}

/// Toby's 17:09 problem: a worker's thread archived itself and a local process could not message it. A crewmate's
/// archived thread is reopened by the message; a thread gone from T3 is replaced by a new one started from the
/// crewmate's brief and history, and the record follows. Each answer says which happened.
#[tokio::test]
async fn a_message_reaches_a_crewmate_whose_thread_is_archived_or_gone() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Library","role":"runs the Library's nightly import","message":"Import tonight's batch."})).await.unwrap();
    let first = l.crew_thread("Library");
    l.reply(&first, "Imported 41 books; two covers missing.", "completed");
    l.pass().await;
    l.with(&first, |t| t["archived"] = json!(true));
    let told = l.call("crew_tell", json!({"name":"Library","message":"Fetch the two missing covers."})).await.unwrap();
    assert_eq!(told, "Told Library: reopened its archived thread and started a turn. Its result arrives as a notice.");
    assert!(l.calls("t3_thread_organize").contains(&json!({"threadId":first,"action":"unarchive"})));
    assert!(t3::workers::unmarked(l.sent_to(&first).last().unwrap()).ends_with("Fetch the two missing covers."));
    l.reply(&first, "Both covers fetched.", "completed");
    l.pass().await;
    // Gone: deleted from T3.
    // Deleted from T3 (the fake numbers new threads by count, so the row stays under another id).
    l.with(&first, |t| t["threadId"] = json!("deleted"));
    let told = l.call("crew_tell", json!({"name":"Library","message":"Check the import log."})).await.unwrap();
    let second = l.crew_thread("Library");
    assert_ne!(second, first, "{told}");
    assert_eq!(told, format!("Told Library: its thread {first} was gone, so it started a new one ({second}) from its brief and history. Its result arrives as a notice."));
    let brief = l.calls("t3_thread_launch").pop().unwrap()["message"].as_str().unwrap().to_owned();
    assert!(brief.contains(&format!("your previous one ({first}) was lost")), "{brief}");
    assert!(brief.contains("Your last result") && brief.contains("Both covers fetched."), "{brief}");
    assert!(brief.contains("from Heimdall: Import tonight's batch.") && brief.ends_with("The message:\nCheck the import log."), "{brief}");
    // Gone between passes while idle: the record drops the thread, and the next message starts a new one.
    l.reply(&second, "Log clean.", "completed");
    l.pass().await;
    // Deleted from T3 (the fake numbers new threads by count, so the row stays under another id).
    l.with(&second, |t| t["threadId"] = json!("deleted"));
    l.crew_pass(&crew).await;
    assert_eq!(crew.store.get("Library").unwrap().unwrap().thread, None);
    let status = l.call("crew_status", json!({"name":"Library"})).await.unwrap();
    assert!(status.contains("\nLibrary · lost its thread") && status.contains(&format!("lost thread {second}: gone from T3")), "{status}");
}

/// T3 unreachable: the message waits in the crewmate's inbox and goes on a later pass, never lost, never doubled.
#[tokio::test]
async fn a_message_that_cannot_go_now_waits_in_the_inbox() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Feedback","role":"reads the feedback inbox","message":"Read today's feedback."})).await.unwrap();
    let thread = l.crew_thread("Feedback");
    l.reply(&thread, "Two reports.", "completed");
    l.pass().await;
    // T3 is restarting: every send and read fails.
    l.s.fail_sends.store(true, std::sync::atomic::Ordering::Release);
    let told = l.call("crew_tell", json!({"name":"Feedback","message":"Fix the first report."})).await.unwrap();
    assert!(told.starts_with("Queued for Feedback: it could not go now ("), "{told}");
    // Many failing passes: never given up, one notice after MAX_ATTEMPTS.
    for _ in 0..(t3::crew::MAX_ATTEMPTS + 3) {
        l.crew_pass(&crew).await;
    }
    assert_eq!(crew.store.pending().unwrap().len(), 1);
    let warned: Vec<_> = l.deliveries().into_iter().filter(|(id, _)| id.starts_with("crew:undelivered:")).collect();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].1.contains("it stays in its inbox"), "{}", warned[0].1);
    // T3 is back: delivered once, then never again.
    l.s.fail_sends.store(false, std::sync::atomic::Ordering::Release);
    l.crew_pass(&crew).await;
    l.crew_pass(&crew).await;
    let sent = l.sent_to(&thread);
    assert_eq!(sent.iter().filter(|m| t3::workers::unmarked(m).ends_with("Fix the first report.")).count(), 1, "{sent:?}");
    assert!(crew.store.pending().unwrap().is_empty());
}

/// A first start that failed is retried with the very same launch, even when the crewmate's history changed in
/// between (review: a rebuilt brief made every retry a REPLAY_CONFLICT).
#[tokio::test]
async fn a_failed_first_start_is_retried_with_the_same_launch() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.s.fail_sends.store(true, std::sync::atomic::Ordering::Release);
    let added = l.call("crew_add", json!({"name":"Late","role":"starts while T3 restarts","message":"Begin."})).await.unwrap();
    assert!(added.contains("Queued for Late: it could not go now"), "{added}");
    l.call("crew_schedule", json!({"action":"add","name":"Late","when":"daily 07:00","message":"Morning run."})).await.unwrap();
    l.s.fail_sends.store(false, std::sync::atomic::Ordering::Release);
    l.crew_pass(&crew).await;
    assert!(crew.store.get("Late").unwrap().unwrap().thread.is_some(), "{:?}", l.calls("t3_thread_launch"));
    assert!(crew.store.pending().unwrap().is_empty());
}

/// A turn that waits on its own sub-agent inside the turn and ends once it is back is not woken again (review).
#[tokio::test]
async fn a_crewmate_whose_sub_agent_ended_within_its_turn_is_not_woken() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Quick","role":"x","message":"Go."})).await.unwrap();
    let thread = l.crew_thread("Quick");
    let agent = l.item(&thread, "subagent", "running", "", json!({"title":"Look it up","subagentId":"node:q"}));
    l.pass().await;
    l.crew_pass(&crew).await;
    l.set_item(&thread, &agent, "completed");
    l.reply(&thread, "Looked it up: done.", "completed");
    l.pass().await;
    for _ in 0..3 {
        l.crew_pass(&crew).await;
    }
    assert!(l.sent_to(&thread).is_empty(), "{:?}", l.sent_to(&thread));
}

/// Bug note 2026-11-15T22-53-59 (the Heimdall app crewmate, 15 Nov 22:23-22:54): turns T3 itself starts for a
/// crewmate (a sub-agent or command finished) that end on an interim waiting line wake nobody; they stay in the
/// crew's history. The answer to Heimdall's own message, even a waiting one, and the self-started turn with the real
/// report while that assignment still has real outstanding work still wake the agent.
#[tokio::test]
async fn a_crewmates_interim_turns_of_its_own_wake_nobody() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.w.set_subagent_hold(0);
    // Bug note 2026-12-05T18-37-42: every ended turn, spoken or kept quiet, tells the islands its result is in.
    let told = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let t = told.clone();
    l.w.on_result_delivered(std::sync::Arc::new(move |thread: &str| t.lock().unwrap().push(thread.to_owned())));
    l.call("crew_add", json!({"name":"App","role":"runs the Heimdall app","message":"Run tonight's pass with three workers."})).await.unwrap();
    let thread = l.crew_thread("App");
    let island = l.item(&thread, "subagent", "running", "", json!({"title":"Crew island","subagentId":"node:island"}));
    l.reply(&thread, "Started; waiting on the three workers.", "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "the answer to Heimdall's message: {:?}", l.deliveries());
    assert!(crew.store.owes(&thread).unwrap(), "real outstanding sub-agent keeps the direct assignment owed");
    for (n, (start, reply)) in [
        ("Subagent \"Relay compaction\" finished", "Still waiting on the compaction check and the crew island."),
        ("Background activity updated", "Nothing has changed."),
        ("Command \"cargo test\" (exit 0) finished", "Still waiting on the crew island branch; nothing else to act on."),
    ]
    .into_iter()
    .enumerate()
    {
        l.new_run(&thread);
        l.item(&thread, "notification", "completed", start, json!({}));
        l.reply(&thread, reply, "completed");
        l.pass().await;
        l.pass().await;
        l.crew_pass(&crew).await;
        assert_eq!(l.deliveries().len(), 1, "interim turn {n} woke the agent: {:?}", l.deliveries());
        assert_eq!(told.lock().unwrap().len(), n + 2, "interim turn {n} still ends its island");
        assert!(crew.store.owes(&thread).unwrap(), "interim turn {n} leaves the owed direct assignment open");
    }
    let status = l.call("crew_status", json!({"name":"App"})).await.unwrap();
    assert!(
        status.contains("result: completed") && status.contains("Still waiting on the crew island branch; nothing else to act on."),
        "{status}"
    );
    // The self-started turn with the real report after the outstanding sub-agent finishes wakes the agent once.
    l.set_item(&thread, &island, "completed");
    l.new_run(&thread);
    l.item(&thread, "notification", "completed", "Subagent \"Crew island\" finished", json!({}));
    l.reply(&thread, "All four branches are merged into the integration branch and the full check passed.", "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[1].1.contains("All four branches are merged"), "{}", got[1].1);
    assert!(!crew.store.owes(&thread).unwrap(), "final report settles the owed assignment");
}

/// Toby, 15 Dec 2026 ("Workers that we've started, when they finish, you Fucking tell me about it."): a direct crew
/// assignment's result reaches the agent however the crewmate's own schedule interleaves with it. Heimdall's message
/// started run A, which ended waiting on its sub-agent (its notice said so); the schedule then fired run S into the
/// idle thread, a routine result for the digest only; T3's own turn N handing over A's sub-agent was read as S's (the
/// thread's latest message) and went to the digest too. Now N answers the owed assignment and is told once, as a
/// result Toby must hear; the schedule's own results stay in the digest.
#[tokio::test]
async fn a_direct_crew_assignment_is_told_when_its_schedule_fired_in_between() {
    let l = Lab::new().await;
    let crew = l.crew();
    // A turn held for its sub-agent goes out at once, naming what it still waits on (the lab's hold is 30 minutes).
    l.w.set_subagent_hold(0);
    let milestone = |thread: &str, run: &str| format!("terminal:{thread}:{run}:completed");
    l.call("crew_add", json!({"name":"Neon","role":"cleans the disk","message":"Clean the stale build folders."})).await.unwrap();
    let thread = l.crew_thread("Neon");
    let assigned = last_run(&l, &thread);
    assert!(crew.store.owes(&thread).unwrap(), "a direct assignment is owed its result");
    let agent = l.item(&thread, "subagent", "running", "", json!({"title":"Scan caches","subagentId":"node:scan"}));
    l.reply(&thread, "Cleanup started; a sub-agent scans the caches.", "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    // Integrated review, 15 Dec: still waiting on its own sub-agent, the turn is progress: context, never a milestone.
    assert_eq!(got[0].0, format!("progress:{thread}:{assigned}:completed"));
    assert!(got[0].1.contains("still waiting on sub-agent 'Scan caches'"), "{}", got[0].1);
    assert_eq!(l.w.told_state(&milestone(&thread, &assigned)).unwrap(), None, "progress is no told-once milestone");
    assert!(crew.store.owes(&thread).unwrap(), "still waiting on its sub-agent: not the whole result yet");
    // The crewmate's own schedule fires into the idle thread meanwhile: routine, the digest only.
    l.call("crew_schedule", json!({"action":"add","name":"Neon","when":"weekly sun 21:00","message":"Weekly disk scan."})).await.unwrap();
    crew.shift_schedules_for_tests(8 * 86_400_000);
    l.crew_pass(&crew).await;
    assert!(l.sent_to(&thread).iter().any(|m| m.contains("Your schedule (passed on by Heimdall):\nWeekly disk scan.")), "{:?}", l.sent_to(&thread));
    let routine = last_run(&l, &thread);
    assert_ne!(routine, assigned, "the schedule started its own turn");
    l.reply(&thread, "Weekly scan: nothing new.", "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "the schedule's result goes to the digest only: {:?}", l.deliveries());
    assert_eq!(l.w.told_state(&milestone(&thread, &routine)).unwrap(), None, "a routine result is never a result Toby must hear");
    assert!(crew.store.owes(&thread).unwrap(), "a routine turn settles nothing owed");
    // T3's own turn hands over the assignment's sub-agent: the assignment's result, told.
    l.set_item(&thread, &agent, "completed");
    l.new_run(&thread);
    l.item(&thread, "notification", "completed", "Subagent \"Scan caches\" finished", json!({}));
    let handed = last_run(&l, &thread);
    l.reply(&thread, "Cleanup finished: 12 GB freed; two caches are left for you to decide.", "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[1].0, milestone(&thread, &handed), "its own milestone, not the schedule's nor the first turn's");
    assert!(got[1].1.contains("Cleanup finished: 12 GB freed") && !got[1].1.contains("[heimdall:"), "{}", got[1].1);
    assert_eq!(l.w.told_state(&got[1].0).unwrap().as_deref(), Some("pending"), "followed until its reply is attested");
    assert_eq!(l.w.told_state(&milestone(&thread, &assigned)).unwrap(), None, "the earlier progress stays context");
    assert!(!crew.store.owes(&thread).unwrap(), "told whole: nothing more owed");
    // Nothing owed now: the schedule's next firing is routine again, the digest only. Its next time was set from now
    // (the same Sunday as at first), so another 8-day shift would land on the first firing's time and id, which the
    // inbox already took; 15 days makes it a firing of its own.
    let fired = |l: &Lab| l.sent_to(&thread).iter().filter(|m| m.contains("Your schedule (passed on by Heimdall):\nWeekly disk scan.")).count();
    assert_eq!(fired(&l), 1);
    crew.shift_schedules_for_tests(15 * 86_400_000);
    l.crew_pass(&crew).await;
    assert_eq!(fired(&l), 2, "the second firing went: {:?}", l.sent_to(&thread));
    let again = last_run(&l, &thread);
    assert!(again != handed && again != routine && again != assigned, "a turn of its own: {again}");
    l.reply(&thread, "Weekly scan: nothing new.", "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "routine stays routine: {got:?}");
    assert!(!got.iter().any(|(id, _)| id.starts_with(&milestone(&thread, &again))), "{got:?}");
    assert_eq!(l.w.told_state(&milestone(&thread, &again)).unwrap(), None);
    assert!(!crew.store.owes(&thread).unwrap(), "a routine firing owes nothing");
}

/// Crew tools replayed under the same operation id answer as the first time: no second crewmate, schedule or retire.
#[tokio::test]
async fn crew_tools_replayed_with_the_same_operation_change_nothing_twice() {
    let l = Lab::new().await;
    let crew = l.crew();
    let p = l.p();
    let add = json!({"name":"Once","role":"x","message":"Hi."});
    let first = l.w.execute("crew_add", add.clone(), "op-add", &p).await.unwrap();
    assert_eq!(l.w.execute("crew_add", add, "op-add", &p).await.unwrap(), first);
    assert_eq!(l.calls("t3_thread_launch").len(), 1);
    let sched = json!({"action":"add","name":"Once","when":"daily 07:00","message":"m"});
    let one = l.w.execute("crew_schedule", sched.clone(), "op-s", &p).await.unwrap();
    assert_eq!(l.w.execute("crew_schedule", sched, "op-s", &p).await.unwrap(), one);
    assert_eq!(crew.store.all_schedules().unwrap().len(), 1);
    let r = l.w.execute("crew_retire", json!({"name":"Once"}), "op-r", &p).await.unwrap();
    assert_eq!(l.w.execute("crew_retire", json!({"name":"Once"}), "op-r", &p).await.unwrap(), r);
}

/// After a forced restart a crewmate's turn ends interrupted: the new Heimdall process resumes it in the same thread
/// by itself with one notice, the interruption itself wakes nothing, and a second failure is reported as usual.
#[tokio::test]
async fn a_crewmate_interrupted_by_a_restart_is_resumed_once_by_itself() {
    let mut l = Lab::new().await;
    let _crew = l.crew();
    l.call("crew_add", json!({"name":"Decider","role":"trains Decider v7","message":"Run the night training."})).await.unwrap();
    let thread = l.crew_thread("Decider");
    l.restart_process();
    let crew = l.crew();
    l.reply(&thread, "Epoch 3 of 8…", "interrupted");
    l.pass().await;
    l.crew_pass(&crew).await;
    let got = l.deliveries();
    assert!(!got.iter().any(|(id, _)| id.starts_with(&format!("terminal:{thread}"))), "the interruption is not news: {got:?}");
    let resumed: Vec<_> = got.iter().filter(|(id, _)| id.starts_with("crew:resumed:")).collect();
    assert_eq!(resumed.len(), 1, "{got:?}");
    assert!(resumed[0].1.starts_with("Crew: Decider's turn ended interrupted; Heimdall resumed it by itself (Told Decider: started a turn in its thread."), "{}", resumed[0].1);
    assert!(l.sent_to(&thread).last().unwrap().contains("your last turn ended interrupted before it finished"));
    l.crew_pass(&crew).await;
    assert_eq!(l.sent_to(&thread).len(), 1, "resumed once");
    // The resumed turn fails too: reported.
    l.reply(&thread, "CUDA? No: the MLX kernel crashed.", "failed");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert!(l.deliveries().iter().any(|(id, t)| id.starts_with(&format!("terminal:{thread}")) && t.contains("the MLX kernel crashed")), "{:?}", l.deliveries());
    assert_eq!(l.sent_to(&thread).len(), 1);
}

/// "Tasks that said I'll report when the worker finishes and then never woke": a crewmate whose turn ended waiting on
/// its sub-agent is woken when that sub-agent has ended and no turn of its own started meanwhile.
#[tokio::test]
async fn a_crewmate_waiting_on_its_sub_job_is_woken_when_it_ends() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Taste","role":"improves the taste model","message":"Label the new batch."})).await.unwrap();
    let thread = l.crew_thread("Taste");
    let agent = l.item(&thread, "subagent", "running", "", json!({"title":"Label batch 12","subagentId":"node:label"}));
    l.reply(&thread, "Labelling runs in a sub-agent; I'll report when it finishes.", "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(crew.state(&crew.store.get("Taste").unwrap().unwrap()), "waiting on its sub-jobs");
    assert!(l.sent_to(&thread).is_empty());
    // The sub-agent ends (a crash), and T3 starts no turn for it.
    l.set_item(&thread, &agent, "failed");
    l.pass().await;
    l.crew_pass(&crew).await; // the work ended: the grace starts
    l.crew_pass(&crew).await; // grace over: woken
    let sent = l.sent_to(&thread);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("the work you were waiting on has ended (Label batch 12)"), "{}", sent[0]);
    l.crew_pass(&crew).await;
    assert_eq!(l.sent_to(&thread).len(), 1, "woken once");
}

/// A crewmate's turn that hits a usage limit moves to the account with quota as a task's does; the crew's record
/// follows the move, and the crew does not resume it a second time.
#[tokio::test]
async fn a_crewmate_moves_account_on_a_usage_limit_like_a_task() {
    use agent::accounts::{AccountQuota, Kind, Window};
    use t3::workers::AccountsHook;
    let l = Lab::new().await;
    let crew = l.crew();
    let now = agent::now_ms();
    let acct = |instance: &str, used: f64| AccountQuota { instance: instance.into(), kind: Kind::Claude, windows: vec![Window { name: "weekly".into(), used_percent: Some(used), resets_at_ms: Some(now + 3 * 86_400_000) }], reached: None, error: None };
    let reading = vec![acct("claudeAgent", 100.0), acct("claudeAgent_claude_code_2", 0.0)];
    let hook: AccountsHook = Arc::new(move |_wait| Ok(reading.clone()));
    l.w.set_accounts(hook);
    l.call("crew_add", json!({"name":"Site","role":"keeps the Heimdall website","message":"Fix the hero."})).await.unwrap();
    let thread = l.crew_thread("Site");
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    l.reply(&thread, "You've hit your weekly limit · resets Nov 19 at 1pm (Europe/Warsaw)", "failed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    // ---- t3native ---- the relay-only harness engine moves crew threads (another account, then Codex or Grok); the
    // task failover stands aside, and the crew does not resume a usage limit either (integration review 21 Nov, F05).
    if cfg!(feature = "relay-only") {
        assert!(l.calls("t3_thread_configure").is_empty() && l.sent_to(&thread).is_empty(), "one owner: the harness engine");
        return;
    }
    assert_eq!(l.calls("t3_thread_configure").len(), 1);
    let sends = l.sent_to(&thread);
    assert_eq!(sends.len(), 1, "the account move's own resume only: {sends:?}");
    assert!(!l.deliveries().iter().any(|(id, _)| id.starts_with("crew:resumed:")));
    let status = l.call("crew_status", json!({"name":"Site"})).await.unwrap();
    assert!(status.contains("on claudeAgent_claude_code_2") && status.contains("runs on claudeAgent_claude_code_2 now"), "{status}");
}

/// Review r3 (neon S6a): in Heimdall T3 a crewmate's turn that stopped on any harness's limit (Codex's
/// `usage_limit_reached`, a spent prepaid balance in T3's error item) is the harness engine's to move: the crew does
/// not resume it on the spent account meanwhile. The personal edition resumes such a turn as before.
#[tokio::test]
async fn a_crewmates_codex_or_balance_limit_is_not_resumed_on_the_spent_account() {
    let l = Lab::new().await;
    let crew = l.crew();
    let resumed = |thread: &str| l.sent_to(thread).iter().any(|m| m.contains("before it finished"));
    // Its reply is the limit.
    l.call("crew_add", json!({"name":"Site","role":"keeps the Heimdall website","message":"Fix the hero."})).await.unwrap();
    let site = l.crew_thread("Site");
    l.reply(&site, "stream error: usage_limit_reached (codexErrorInfo)", "failed");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(resumed(&site), !cfg!(feature = "relay-only"), "{:?}", l.sent_to(&site));
    // Its reply is ordinary; T3's error item of the run says the balance is spent.
    l.call("crew_add", json!({"name":"Docs","role":"keeps the docs","message":"Update the guide."})).await.unwrap();
    let docs = l.crew_thread("Docs");
    l.item(&docs, "error", "completed", "402 Payment Required: insufficient credit balance", json!({}));
    l.reply(&docs, "I was halfway through the guide.", "failed");
    l.pass().await;
    l.crew_pass(&crew).await;
    l.crew_pass(&crew).await;
    assert_eq!(resumed(&docs), !cfg!(feature = "relay-only"), "{:?}", l.sent_to(&docs));
}

/// Review r3 (neon S6b): the harness engine's resume for a crewmate goes through its inbox; while the crewmate is paused
/// and its latest turn was a project tool's, the inbox holds it, and the engine's port says so (`Port::held`), so the
/// move's check waits for it. Unpaused, it is delivered and no longer held.
#[tokio::test]
async fn a_harness_resume_for_a_paused_crewmate_is_held_in_its_inbox_until_unpaused() {
    use t3::harness::Port;
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Notes","role":"acts on Toby's notes","message":"Say hello."})).await.unwrap();
    let thread = l.crew_thread("Notes");
    l.reply(&thread, "Ready.", "completed");
    l.pass().await;
    let data = l.dir.path().to_owned();
    let note = data.join("note.txt");
    std::fs::write(&note, "Toby's note: shorter.").unwrap();
    t3::crew::cli(&["tell".into(), "Notes".into(), note.to_string_lossy().into()], || Ok(data.clone()), &mut std::io::empty()).unwrap();
    l.crew_pass(&crew).await;
    l.reply(&thread, "stream error: usage_limit_reached (codexErrorInfo)", "failed");
    l.pass().await;
    l.call("crew_change", json!({"name":"Notes","paused":true})).await.unwrap();
    let sent = l.sent_to(&thread).len();
    l.call("crew_tell", json!({"name":"Notes","message":"Hold this too."})).await.unwrap();
    l.crew_pass(&crew).await;
    assert_eq!(l.sent_to(&thread).len(), sent, "an agent message cannot bypass a pause");
    let mut port = t3::harness::ClientPort::new(&l.w.client, data.clone(), &data);
    port.workers = Some(l.w.as_ref());
    assert!(!port.held(&thread));
    port.send(&thread, "Your run stopped: Codex hit its usage limit. Heimdall moved this thread.", "heimdall-harness-t-r-claudeAgent").await.unwrap();
    assert!(port.held(&thread), "queued in the inbox");
    let before = l.sent_to(&thread).len();
    l.crew_pass(&crew).await;
    assert!(port.held(&thread) && l.sent_to(&thread).len() == before, "held while paused");
    l.call("crew_change", json!({"name":"Notes","paused":false})).await.unwrap();
    l.crew_pass(&crew).await;
    assert!(!port.held(&thread), "delivered once unpaused");
    assert!(l.sent_to(&thread).iter().any(|m| m.contains("Heimdall moved this thread")), "{:?}", l.sent_to(&thread));
}

/// The way in for Toby's project tools (`heimdall --crew tell`): queued in the crew's store without waking the agent,
/// delivered on the next pass marked as a project tool's, recorded, and its result kept in the history for the digest
/// rather than sent to the agent, unless it asks something of Toby. It can only reach an existing crewmate.
#[tokio::test]
async fn the_local_command_queues_for_a_crewmate_and_its_result_goes_to_the_digest() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Notes","role":"acts on Toby's notes on the hub","message":"Say hello."})).await.unwrap();
    let thread = l.crew_thread("Notes");
    l.reply(&thread, "Ready.", "completed");
    l.pass().await;
    let _ = l.call("crew_status", json!({})).await.unwrap(); // the agent looked
    let data = l.dir.path().to_owned();
    let note = data.join("note.txt");
    std::fs::write(&note, "Toby's note on draft 4: shorter, no emoji.").unwrap();
    let mut stdin = std::io::empty();
    let line = t3::crew::cli(&["tell".into(), "notes".into(), note.to_string_lossy().into(), "--id".into(), "n4".into()], || Ok(data.clone()), &mut stdin).unwrap();
    assert_eq!(line, "Queued for Notes as message 2; Heimdall delivers it on its next pass (within a minute while it runs) and keeps it in Notes's history.");
    // The same id again is the same message.
    t3::crew::cli(&["tell".into(), "Notes".into(), note.to_string_lossy().into(), "--id".into(), "n4".into()], || Ok(data.clone()), &mut stdin).unwrap();
    let before = l.deliveries().len();
    l.crew_pass(&crew).await;
    let sent = l.sent_to(&thread);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("From one of the project's tools on the Mac (passed on by Heimdall):\nToby's note on draft 4"), "{}", sent[0]);
    l.reply(&thread, "Draft 4 shortened and saved. Nothing needs Toby.", "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), before, "no wake for a routine result: {:?}", l.deliveries());
    let digest = l.call("crew_status", json!({})).await.unwrap();
    assert!(digest.contains("Notes · idle · acts on Toby's notes on the hub · claude-opus-5-5 medium · the main Claude account (claudeAgent) · 1 in (1 routine), 1 results; last: Draft 4 shortened"), "{digest}");
    let again = l.call("crew_status", json!({})).await.unwrap();
    assert!(again.contains("· nothing"), "{again}");
    // A routine result that asks Toby something reaches the agent.
    std::fs::write(&note, "Toby's note: post draft 5?").unwrap();
    t3::crew::cli(&["tell".into(), "Notes".into(), note.to_string_lossy().into()], || Ok(data.clone()), &mut stdin).unwrap();
    l.crew_pass(&crew).await;
    l.reply(&thread, "Draft 5 is ready.\n\nShould I post it? Default: hold.", "completed");
    l.pass().await;
    assert!(l.deliveries().iter().any(|(_, t)| t.contains("Should I post it?")), "{:?}", l.deliveries());
    // Only an existing crewmate; nothing but tell, list and the migration's import.
    let e = t3::crew::cli(&["tell".into(), "Nobody".into(), note.to_string_lossy().into()], || Ok(data.clone()), &mut stdin).unwrap_err().to_string();
    assert!(e.starts_with("NO_CREWMATE: no crewmate is called 'Nobody'"), "{e}");
    assert!(t3::crew::cli(&["add".into(), "X".into()], || Ok(data.clone()), &mut stdin).is_err());
    assert!(t3::crew::cli(&["list".into()], || Ok(data.clone()), &mut stdin).unwrap().starts_with("Notes · acts on"));
}

/// A crewmate's schedule fires straight into its thread without a turn of the agent; the firing and its result are
/// in the history. Retiring it ends its schedules and archives its thread; crew_add brings it back with its history.
#[tokio::test]
async fn a_crew_schedule_fires_into_its_thread_and_retiring_ends_it() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Weekly","role":"runs the weekly project cycle","message":"Introduce yourself."})).await.unwrap();
    let thread = l.crew_thread("Weekly");
    l.reply(&thread, "Hello.", "completed");
    l.pass().await;
    let added = l.call("crew_schedule", json!({"action":"add","name":"Weekly","when":"weekly sun 21:00","message":"Run the weekly project cycle."})).await.unwrap();
    assert!(added.starts_with("Schedule 1 for Weekly: weekly sun 21:00, first at Sun"), "{added}");
    assert!(l.call("crew_schedule", json!({})).await.unwrap().starts_with("1 · Weekly · weekly sun 21:00 · next Sun"));
    l.crew_pass(&crew).await;
    assert!(l.sent_to(&thread).is_empty(), "not due yet");
    crew.shift_schedules_for_tests(8 * 86_400_000);
    let before = l.deliveries().len();
    l.crew_pass(&crew).await;
    l.crew_pass(&crew).await;
    let sent = l.sent_to(&thread);
    assert_eq!(sent.len(), 1, "fired once: {sent:?}");
    assert!(sent[0].contains("Your schedule (passed on by Heimdall):\nRun the weekly project cycle."), "{}", sent[0]);
    assert_eq!(l.deliveries().len(), before);
    let status = l.call("crew_status", json!({"name":"Weekly"})).await.unwrap();
    assert!(status.contains("Schedule 1: weekly sun 21:00, next") && status.contains("schedule 1 (weekly sun 21:00) fired"), "{status}");
    let retired = l.call("crew_retire", json!({"name":"Weekly","reason":"Toby dropped it"})).await.unwrap();
    assert!(retired.starts_with("Weekly retired; its history stays"), "{retired}");
    assert!(l.calls("t3_thread_organize").contains(&json!({"threadId":thread,"action":"archive"})));
    assert!(l.call("crew_tell", json!({"name":"Weekly","message":"x"})).await.unwrap_err().to_string().starts_with("CREW_RETIRED"));
    assert_eq!(l.call("crew_schedule", json!({})).await.unwrap(), "No crew schedules.");
    let back = l.call("crew_add", json!({"name":"Weekly","role":"runs the weekly project cycle"})).await.unwrap();
    assert!(back.starts_with("Crewmate Weekly re-added with its history"), "{back}");
    // Review 23 Nov: retiring archived its thread, so the re-added crewmate starts a fresh one, not the archived body.
    assert!(back.ends_with("Its thread starts with its first message (crew_tell)."), "{back}");
    assert_eq!(crew.store.get("Weekly").unwrap().unwrap().thread, None);
    let before = l.sent_to(&thread).len();
    l.call("crew_tell", json!({"name":"Weekly","message":"Back to work."})).await.unwrap();
    let fresh = l.crew_thread("Weekly");
    assert_ne!(fresh, thread, "a new thread");
    assert_eq!(l.sent_to(&thread).len(), before, "nothing more goes to the archived one");
    // A body still unarchived in T3 (unarchived by hand) is kept on a re-add.
    l.call("crew_retire", json!({"name":"Weekly"})).await.unwrap();
    for t in l.s.threads.lock().unwrap().iter_mut().filter(|t| t["threadId"] == fresh.as_str()) {
        t["archived"] = json!(false);
    }
    let back = l.call("crew_add", json!({"name":"Weekly","role":"runs the weekly project cycle"})).await.unwrap();
    assert!(back.ends_with(&format!("Its body is still thread {fresh}.")), "{back}");
    assert_eq!(l.crew_thread("Weekly"), fresh);
}

/// Re-adding (Toby, 17:11): an existing T3 thread becomes a crewmate's body in one call, and a crewmate can be
/// pointed at another thread. The migration's import names threads that the next pass adopts.
#[tokio::test]
async fn an_existing_thread_is_adopted_as_a_crewmates_body() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.toby_thread("t-old-worker", "SocialHub worker", 2);
    let added = l.call("crew_add", json!({"name":"Builder","role":"builds the hub","thread":"t-old-worker"})).await.unwrap();
    assert!(added.ends_with("Its body is thread t-old-worker."), "{added}");
    assert!(l.w.owns_task("t-old-worker").unwrap());
    l.pass().await;
    assert!(l.deliveries().is_empty(), "its old runs are not news: {:?}", l.deliveries());
    let told = l.call("crew_tell", json!({"name":"Builder","message":"Add the Sponsor button."})).await.unwrap();
    assert_eq!(told, "Told Builder: started a turn in its thread. Its result arrives as a notice.");
    l.toby_thread("t-other", "Hub v2", 1);
    let moved = l.call("crew_change", json!({"name":"Builder","thread":"t-other"})).await.unwrap();
    assert_eq!(moved, "Builder: changed thread.");
    assert_eq!(l.crew_thread("Builder"), "t-other");
    // The registry import: threads adopted on the next pass.
    let reg = l.dir.path().join("Assistant");
    std::fs::create_dir_all(&reg).unwrap();
    // A thread Heimdall started (as the registry's were), and one of Toby's own, which the import may not take.
    let dec = l.delegate("Decider v7").await;
    l.toby_thread("t-toby", "Toby's own", 1);
    std::fs::write(reg.join("workers.md"), format!("## Active\n- Decider v7 · plan, data, trainer · {dec} · Opus 5.5 medium (claudeAgent) · Projects/Heimdall/lab/decider-v7/WORKER.md (to write) · 14 Nov\n- Grab · x · t-toby · Opus 5.5 · a/WORKER.md · 14 Nov\n")).unwrap();
    let data = l.dir.path().to_owned();
    let line = t3::crew::cli(&["import".into(), reg.join("workers.md").to_string_lossy().into()], || Ok(data.clone()), &mut std::io::empty()).unwrap();
    assert_eq!(line, "Imported 2 crewmates: Decider v7, Grab; Heimdall adopts their threads on its next pass.");
    l.crew_pass(&crew).await;
    assert!(crew.store.get("Decider v7").unwrap().unwrap().adopted);
    assert_eq!(crew.store.crewmate_of(&dec).unwrap().as_deref(), Some("Decider v7"));
    assert_eq!(crew.store.get("Grab").unwrap().unwrap().thread, None);
    assert!(!l.w.owns_task("t-toby").unwrap());
}

/// Bug note 2026-11-22T17-06-10: after crew_change moved a crewmate to a new thread, its old thread still counted as a
/// crew thread (archive refused with CREW_THREAD naming a crewmate crew_status no longer listed). A retired crewmate's
/// row held it. Now only an active crewmate's thread is a crew thread, a move takes the thread off retired rows, and the
/// old body is released and can be archived.
#[tokio::test]
async fn a_moved_crewmates_old_thread_is_released_and_can_be_archived() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.toby_thread("t-old", "SocialHub notes", 1);
    l.toby_thread("t-mid", "SocialHub", 1);
    l.toby_thread("t-new", "SocialHub v2", 1);
    l.call("crew_add", json!({"name":"SocialHub, notes","role":"passes on notes","thread":"t-old"})).await.unwrap();
    l.call("crew_retire", json!({"name":"SocialHub, notes"})).await.unwrap();
    l.call("crew_add", json!({"name":"SocialHub","role":"runs the hub","thread":"t-mid"})).await.unwrap();
    // The live sequence: the crewmate took the retired one's thread, then moved on to a new one.
    l.call("crew_change", json!({"name":"SocialHub","thread":"t-old"})).await.unwrap();
    assert_eq!(crew.store.get("SocialHub, notes").unwrap().unwrap().thread, None, "one thread, one crewmate");
    assert!(crew.store.crewmate_of("t-mid").unwrap().is_none(), "t-mid was released");
    l.call("crew_change", json!({"name":"SocialHub","thread":"t-new"})).await.unwrap();
    assert_eq!(l.crew_thread("SocialHub"), "t-new");
    assert!(crew.store.crewmate_of("t-old").unwrap().is_none(), "the old thread is no crew thread");
    assert!(crew.store.history_lines("SocialHub", 0, 50).unwrap().iter().any(|h| h.contains("released its old thread t-old")));
    for (tool, args) in [
        ("task_cancel", json!({"taskId":"t-old"})),
        ("t3_call", json!({"tool":"t3_thread_organize","args":{"threadId":"t-mid","action":"archive"}})),
    ] {
        if let Err(e) = l.call(tool, args.clone()).await {
            assert!(!e.to_string().contains("CREW_THREAD"), "{tool} {args}: {e}");
        }
    }
    // The new body is still guarded, and another crewmate cannot take it.
    assert!(l.call("task_cancel", json!({"taskId":"t-new"})).await.unwrap_err().to_string().starts_with("CREW_THREAD: t-new is crewmate SocialHub's thread"));
    l.call("crew_add", json!({"name":"Other","role":"x"})).await.unwrap();
    assert!(l.call("crew_change", json!({"name":"Other","thread":"t-new"})).await.unwrap_err().to_string().contains("CREW_THREAD"));
    // A retired crewmate holding a thread never makes it a crew thread.
    l.toby_thread("t-gone", "Retired", 1);
    l.call("crew_add", json!({"name":"Gone","role":"x","thread":"t-gone"})).await.unwrap();
    l.call("crew_retire", json!({"name":"Gone"})).await.unwrap();
    assert!(crew.store.crewmate_of("t-gone").unwrap().is_none());
}
// ---- end crewmates ----

/// The app's watcher runs the crew's pass: a project tool's message queued while Heimdall runs is delivered by the
/// next control-plane pass, with nobody calling the crew.
#[tokio::test]
async fn the_watcher_delivers_a_queued_crew_message() {
    let l = Lab::new().await;
    let _crew = l.crew();
    l.call("crew_add", json!({"name":"Hub","role":"runs the social hub","message":"Start."})).await.unwrap();
    let thread = l.crew_thread("Hub");
    l.reply(&thread, "Started.", "completed");
    let data = l.dir.path().to_owned();
    let note = data.join("n.txt");
    std::fs::write(&note, "A note from the hub.").unwrap();
    t3::crew::cli(&["tell".into(), "Hub".into(), note.to_string_lossy().into()], || Ok(data.clone()), &mut std::io::empty()).unwrap();
    let (stop, task) = l.watcher();
    for _ in 0..100 {
        if l.sent_to(&thread).len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop.send(true).unwrap();
    task.await.unwrap();
    assert!(t3::workers::unmarked(&l.sent_to(&thread)[0]).ends_with("A note from the hub."), "{:?}", l.sent_to(&thread));
}

/// Bug notes 2026-11-17T10-49-51 and 18-55-03 (and 16 Nov 21:52): three phantom approval notices. Each fired as a
/// full-access turn ended on its checkpoint: T3 marks a finished turn's run "waiting" while it finalises it, and counts
/// every pending runtime request (a dynamic tool call too), so a "waiting" or counted thread with no approval card was
/// read as waiting on Toby. No card, no approval notice, for the task (the training worker, run 67) and for a
/// sub-agent (the social media worker's 'Opus: launcher rig + first absurd impact Short', run 4); the finished turn
/// still wakes with its reply. A real prompt on that sub-agent is the worker's own (Toby, 14 Dec 18:10).
#[tokio::test]
async fn a_turn_ending_on_its_checkpoint_is_no_approval() {
    let l = Lab::new().await;
    let task = l.delegate("Training crew").await;
    l.item(&task, "dynamic_tool", "completed", "t3_background_wait", json!({}));
    l.item(&task, "assistant_message", "completed", "Waiting on the texts agent; spot check later.", json!({}));
    l.item(&task, "checkpoint", "completed", "67", json!({}));
    let run = l.with(&task, |t| t["runs"].as_array().unwrap().last().unwrap()["runId"].as_str().unwrap().to_owned());
    // T3 finalising the turn: "waiting", nothing listed; then a dynamic tool call counted on top.
    l.set_run(&task, &run, "waiting");
    l.pass().await;
    l.with(&task, |t| t["approvals"] = json!(1));
    l.pass().await;
    // A sub-agent of the task, its turn ended on its checkpoint the same way, a background render still running.
    l.item(&task, "subagent", "running", "", json!({"title":"Opus: launcher rig + first absurd impact Short"}));
    l.sub_thread("c-rig", "Opus: launcher rig + first absurd impact Short", &task, "waiting", json!([]));
    l.item("c-rig", "command_execution", "completed", "$ blender -b rig.blend -a &", json!({}));
    l.item("c-rig", "assistant_message", "completed", "The render runs in the background.", json!({}));
    l.item("c-rig", "checkpoint", "completed", "4", json!({}));
    l.with("c-rig", |t| t["approvals"] = json!(1));
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert!(!got.iter().any(|(id, _)| id.starts_with("approval:")), "{got:?}");
    let status = l.call("task_status", json!({"taskId":task})).await.unwrap();
    assert!(!status.contains("approval in T3"), "{status}");
    // A real prompt on the sub-agent: Toby, 14 Dec 18:10, it is the task's own and stays with the task.
    l.item("c-rig", "approval_request", "waiting", "", json!({}));
    l.pass().await;
    let got = l.deliveries();
    assert!(!got.iter().any(|(id, t)| id.contains("c-rig") || t.contains("launcher rig")), "{got:?}");
}

/// Bug note 2026-11-18T15-03-35, replayed from task mcp:14ce084b (the relay latency test): its turn ended at 14:46:49
/// "Waiting for the run to finish; I'll pick it up when it exits" with its bench running in the background. At 14:47:03
/// the relay moved it to the main account with T3's own thread_configure; T3 restarted its session and Claude killed
/// the bench at 14:47:05 (its output file held only "[killed]"; the bench wrote to its own run.log). Heimdall found
/// nothing writing the file, took the command as finished, said "completed … It closes itself now" and archived the
/// task; nothing woke it. Now a move through Heimdall is refused while the bench runs, a kill is said plainly and keeps
/// the task open, a kill after the result went out gets its own notice, and the agent's own TaskStop is no kill.
#[tokio::test]
async fn a_killed_background_command_is_said_plainly_and_keeps_its_task_open() {
    let l = Lab::new().await;
    let task = l.delegate("Relay latency").await;
    let mut bench = Background::start(l.dir.path(), "bn3yh7xwe");
    let command = "cd /Users/t/Workspace/Projects/Heimdall/lab/relay-latency-2026-11-18 && env -u CLAUDE_CONFIG_DIR python3 -I bench.py results.jsonl --rounds 5 > run.log 2>&1";
    l.item(&task, "command_execution", "completed", &bench.item(command, "bn3yh7xwe"), json!({}));
    l.item(&task, "dynamic_tool", "completed", "t3_background_wait", json!({}));
    l.item(&task, "assistant_message", "completed", "Waiting for the run to finish; I'll pick it up when it exits.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert!(l.deliveries().is_empty(), "the bench runs: {:?}", l.deliveries());
    // The relay's move, made through Heimdall: refused while the bench runs; nothing is reconfigured.
    let mv = json!({"tool":"t3_thread_configure","args":{"threadId":task,"modelSelection":{"instanceId":"claudeAgent_claude_code_2","model":"claude-opus-5-5","options":[{"id":"effort","value":"medium"}]}}});
    let e = l.call("t3_call", mv.clone()).await.unwrap_err().to_string();
    assert!(e.starts_with(&format!("MOVE_KILLS_WORK: moving {task} to claudeAgent_claude_code_2 restarts its session")) && e.contains("bench.py"), "{e}");
    assert!(l.calls("t3_thread_configure").is_empty());
    // The move made with T3's own tool anyway: the session restarts and the bench is killed.
    bench.killed();
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    let notice = &got[0].1;
    assert!(notice.contains("Its background command was killed before it finished, so nothing will wake the task for it: cd /Users/t/Workspace/Projects/Heimdall/lab/relay-latency"), "{notice}");
    assert!(notice.contains("send it a message to run it again") && notice.contains("Waiting for the run to finish"), "{notice}");
    assert!(!closed(&l, &task), "a task whose work was killed does not close itself: {notice}");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "said once: {:?}", l.deliveries());
    assert!(l.calls("t3_thread_organize").is_empty(), "never archived: {:?}", l.calls("t3_thread_organize"));

    // Run again; its result goes out while the bench still runs (the hold is over), then the bench is killed.
    l.w.set_hold_timing(0, 0);
    let mut again = Background::start(l.dir.path(), "b5blw9jvw");
    l.call("t3_thread_send", json!({"threadId":task,"message":"The run was killed; start it again."})).await.unwrap();
    l.item(&task, "command_execution", "completed", &again.item(command, "b5blw9jvw"), json!({}));
    l.item(&task, "assistant_message", "completed", "Bench restarted; it runs in the background.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[1].1.contains("It still has background work running: cd /Users/t/") && !closed(&l, &task), "{}", got[1].1);
    again.killed();
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got[2].0.starts_with(&format!("killed:{task}:")), "{}", got[2].0);
    assert!(got[2].1.starts_with("Task '") && got[2].1.contains(&format!("({task}): Its background command was killed before it finished")), "{}", got[2].1);
    l.pass().await;
    assert_eq!(l.deliveries().len(), 3, "said once: {:?}", l.deliveries());
    assert!(l.calls("t3_thread_organize").is_empty());
    // Nothing of it runs now: the same move goes through.
    l.call("t3_call", mv).await.unwrap();
    assert_eq!(l.calls("t3_thread_configure").len(), 1);

    // The agent stopping its own command (TaskStop; Claude writes "[killed]" then too) is no kill to report.
    let mut own = Background::start(l.dir.path(), "bstop1");
    l.call("t3_thread_send", json!({"threadId":task,"message":"Stop the bench and report what you have."})).await.unwrap();
    l.item(&task, "command_execution", "completed", &own.item(command, "bstop1"), json!({}));
    own.killed();
    l.item(&task, "dynamic_tool", "completed", r#"{"toolName":"TaskStop","input":{"task_id":"bstop1"}}"#, json!({}));
    l.item(&task, "assistant_message", "completed", "Stopped the bench; Opus leads on first token.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    let last = got.iter().find(|d| d.1.contains("Opus leads on first token")).unwrap_or_else(|| panic!("{got:?}"));
    assert!(!last.1.contains("killed"), "{}", last.1);
    assert!(!got.iter().any(|d| d.0.starts_with(&format!("killed:{task}:")) && d.1.contains("bstop1")), "{got:?}");
}

/// Bug note 2026-11-18T17-15-37, replayed from the Social media worker (mcp:2908c865): its turn of 15:55 left nine
/// render builders running for 1.5 h, and that turn went out at the 30-minute hold (16:25). The relay then sent six
/// crew_tells (16:26 to 17:09); the worker answered at 17:00, 17:05, 17:06 and 17:09, but each answer was held for
/// the same builders, each new message restarted the hold, no notice reached the relay, and crew_status still showed
/// the 16:25 result. Now a turn answering a message while only earlier work still runs goes out at once, naming that
/// work; a turn that starts work of its own is held for it as before.
#[tokio::test]
async fn a_crewmates_answer_to_a_message_is_not_held_for_its_earlier_sub_jobs() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Social media worker","role":"runs the hub","message":"Build batch 11."})).await.unwrap();
    let thread = l.crew_thread("Social media worker");
    for title in ["B11 Launcher 01c (resumed)", "B11 Launcher 02b (resumed)", "B11 Cassini v3 (resumed)"] {
        l.item(&thread, "subagent", "running", "", json!({"title":title}));
    }
    l.reply(&thread, "Nine builders are running; I'll put each on the hub as it lands.", "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert!(l.deliveries().is_empty(), "the turn that started them waits for them: {:?}", l.deliveries());
    tokio::time::sleep(Duration::from_millis(5)).await;
    let asks = [
        ("Follow-up on the public-upload rule: rewrite the timed jobs.", "Both timed jobs exist and fire 20 minutes before their slots."),
        ("A new posting rule from Toby: a window every three hours.", "The three-hour grid is in place."),
        ("A question from Toby at 17:05: how is the batch doing?", "Toby, here is how the batch stands: nine builders share one graphics card."),
    ];
    for (k, (ask, answer)) in asks.iter().enumerate() {
        let told = l.call("crew_tell", json!({"name":"Social media worker","message":ask})).await.unwrap();
        assert!(told.ends_with("Its result arrives as a notice."), "{told}");
        l.reply(&thread, answer, "completed");
        l.pass().await;
        l.crew_pass(&crew).await;
        let got = l.deliveries();
        assert_eq!(got.len(), k + 1, "answer {k} arrives at once: {got:?}");
        assert!(got[k].1.contains(answer) && got[k].1.contains("It is still waiting on sub-agents ") && got[k].1.contains("'B11 Launcher 01c (resumed)'"), "{}", got[k].1);
    }
    let status = l.call("crew_status", json!({"name":"Social media worker"})).await.unwrap();
    assert!(status.contains("here is how the batch stands"), "the latest result: {status}");
    // A turn that starts a builder of its own waits for it, as before.
    l.call("crew_tell", json!({"name":"Social media worker","message":"Start the pendulum Short."})).await.unwrap();
    l.item(&thread, "subagent", "running", "", json!({"title":"B12 Pendulum"}));
    l.reply(&thread, "Started a builder for the pendulum; I'll report when it lands.", "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 3, "held for the work it started: {:?}", l.deliveries());
}

/// Bug note 2026-12-15T00-44-34, replayed from the training crewmate (mcp:d7d1dfff, 15 Dec): its turn started V10's
/// data preparation and an urgent static Jarvis report as sub-agents. At 00:39 T3 handed the finished report over and
/// the turn ended "Done: the replacement Jarvis report is ready" with its path, while V10 still ran: it was held for
/// V10, then dropped when Heimdall's next message started a turn at 00:46, so the path never reached the relay. Now a
/// turn reporting a finished part goes out at once, naming the sub-jobs still running, with the earlier progress it
/// carries; nothing is told twice; and a held progress turn that a message supersedes rides in the next notice.
#[tokio::test]
async fn a_finished_report_reaches_the_relay_while_unrelated_sub_jobs_run_and_nothing_is_lost_or_doubled() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"TrainingLab","role":"owns every training run","message":"Start V10 and fix the black Jarvis page."})).await.unwrap();
    let thread = l.crew_thread("TrainingLab");
    l.item(&thread, "subagent", "running", "", json!({"title":"Build and run V10 local data preparation"}));
    let jarvis = l.item(&thread, "subagent", "running", "", json!({"title":"Urgent static Jarvis island report"}));
    l.reply(&thread, "Progress: V10 preparation and the static Jarvis copy are underway.", "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert!(l.deliveries().is_empty(), "the turn that started them waits for them: {:?}", l.deliveries());
    // The Jarvis sub-agent finishes; T3's hand-over turn reports the page while V10 runs on.
    let page = l.dir.path().join("jarvis-progress-20261215.html");
    std::fs::write(&page, "<!doctype html><title>Jarvis</title><p>Static.</p>").unwrap();
    l.set_item(&thread, &jarvis, "completed");
    l.new_run(&thread);
    l.item(&thread, "notification", "completed", "Subagent \"Urgent static Jarvis island report\" finished", json!({}));
    let done = format!("Done: the replacement Jarvis report is ready for island delivery.\n\n[Static HTML]({})\n\nV10 preparation continues.", page.display());
    l.reply(&thread, &done, "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "the report goes out now: {got:?}");
    let n = &got[0].1;
    assert!(n.contains("Done: the replacement Jarvis report is ready") && n.contains(&page.display().to_string()), "{n}");
    assert!(n.contains("It is still waiting on sub-agent 'Build and run V10 local data preparation'; a later result may follow."), "only V10 is named, not the finished Jarvis job: {n}");
    assert!(n.contains("Progress: V10 preparation and the static Jarvis copy are underway."), "the earlier turn rides along: {n}");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 1, "told once: {:?}", l.deliveries());
    // A later hand-over turn that is only progress is held for V10 as before; Heimdall's next message supersedes it,
    // and its reply rides in the answer's notice, once, with neither the report nor the first progress again.
    l.new_run(&thread);
    l.item(&thread, "notification", "completed", "Background activity updated", json!({}));
    l.reply(&thread, "Progress: V10's first pass wrote 102,015 rows; corrections are underway.", "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 1, "progress is held: {:?}", l.deliveries());
    tokio::time::sleep(Duration::from_millis(5)).await;
    l.call("crew_tell", json!({"name":"TrainingLab","message":"Toby 00:45 selected G4. Plan only."})).await.unwrap();
    l.reply(&thread, "Planning G4 now; nothing launched.", "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "the answer goes out at once: {got:?}");
    let n = &got[1].1;
    assert!(n.contains("Planning G4 now") && n.contains("Progress: V10's first pass wrote 102,015 rows"), "the superseded turn is carried: {n}");
    assert!(!n.contains("Done: the replacement Jarvis report") && !n.contains("static Jarvis copy are underway"), "nothing told twice: {n}");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 2, "{:?}", l.deliveries());
    // Bug note 2026-12-15T01-07-11 (run 262, 01:04): a turn answering a message starts sub-jobs of its own and ends
    // "Done:" with the mmBERT page. Held for the work it started before; now it goes out at once, and only once.
    let mmbert = l.dir.path().join("mmbert-v10-progress.html");
    std::fs::write(&mmbert, "<!doctype html><title>mmBERT</title>").unwrap();
    l.call("crew_tell", json!({"name":"TrainingLab","message":"Prepare the refreshable mmBERT report now."})).await.unwrap();
    l.item(&thread, "subagent", "running", "", json!({"title":"G4-only Mac launch and asynchronous supervision offline"}));
    l.reply(&thread, &format!("Done: the [mmBERT V10 progress report]({}) is ready for island delivery.", mmbert.display()), "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    let got = l.deliveries();
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(got[2].1.contains("mmBERT V10 progress report") && got[2].1.contains("'G4-only Mac launch and asynchronous supervision offline'"), "{}", got[2].1);
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 3, "told once: {:?}", l.deliveries());
}

/// Review of bug note 2026-12-15T00-44-34: Heimdall's send into its own task moved the followed run at once, so when
/// the answer was short and ended before the next pass, that pass already followed the new run, never saw the held
/// turn superseded, and its reply was lost. The send now carries it, once, and a later answer does not carry it again.
#[tokio::test]
async fn a_held_turn_is_carried_when_a_send_and_its_short_answer_land_between_passes() {
    let l = Lab::new().await;
    l.w.set_self_close(false);
    let task = l.delegate("Training").await;
    l.item(&task, "subagent", "running", "", json!({"title":"V10 preparation"}));
    l.reply(&task, "Progress: V10 preparation is underway.", "completed");
    l.pass().await;
    assert!(l.deliveries().is_empty(), "held for the work it started: {:?}", l.deliveries());
    tokio::time::sleep(Duration::from_millis(5)).await;
    // The send and its whole answer land before the next pass.
    l.call("t3_thread_send", json!({"threadId":task,"message":"Plan G4 only."})).await.unwrap();
    l.reply(&task, "Planning G4 now; nothing launched.", "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "the answer goes out at once: {got:?}");
    assert!(got[0].1.contains("Planning G4 now") && got[0].1.contains("Progress: V10 preparation is underway."), "the held turn is carried: {}", got[0].1);
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "told once: {:?}", l.deliveries());
    // The next answer carries nothing already told.
    l.call("t3_thread_send", json!({"threadId":task,"message":"And the budget?"})).await.unwrap();
    l.reply(&task, "Budget is unchanged.", "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[1].1.contains("Budget is unchanged.") && !got[1].1.contains("V10 preparation is underway") && !got[1].1.contains("Planning G4 now"), "nothing told twice: {}", got[1].1);
}

/// The run id of a thread's latest run in the fake.
fn last_run(l: &Lab, task: &str) -> String {
    l.with(task, |t| t["runs"].as_array().unwrap().last().unwrap()["runId"].as_str().unwrap().to_owned())
}

/// Bug note 2026-12-15T02-53-07, the exact sequence: the Bugnotes investigation sent a progress turn (02:48), the relay
/// said a summary of it and that playback was attested; the formal result followed (02:51:59) with five issues still
/// open. It went out as "Toby already heard about this task at 02:48", the relay answered NO_REPLY (02:52:02), and the
/// completion was never said. Now an earlier milestone never marks a later one: the result goes out whole, with no
/// "already heard" or "nothing new", and it stays unsettled until its own reply is attested. (Bug note
/// 2026-11-14T17-22-39 still holds: a task T3 ran on another model says so.)
#[tokio::test]
async fn an_earlier_progress_line_toby_heard_never_marks_the_formal_result_as_heard() {
    let l = Lab::new().await;
    l.w.set_self_close(false); // the same task answers twice
    let task = l.delegate("Bugnotes investigation").await;
    l.reply(&task, "Progress: two of the five bug notes are traced; the other three are next.", "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    let progress = got[0].0.clone();
    assert_eq!(progress, format!("terminal:{task}:{}:completed", last_run(&l, &task)));
    // 02:48: the relay's summary of the progress turn played to its end, as the reply to that very delivery.
    let summary = "Two of the five bug notes are traced so far; the investigation goes on.";
    assert_eq!(l.w.told_answer(&t3::told::delivery_key(&progress), summary, agent::now_ms(), t3::told::Reached::Played).unwrap(), Some(task.clone()));
    l.w.told_reply(summary, agent::now_ms()).unwrap();
    assert_eq!(l.w.told_state(&progress).unwrap().as_deref(), Some("heard"));
    // 02:51:59: the formal result, sharing most of its words with what he heard, on a model T3 lowered.
    l.call("t3_thread_send", json!({"threadId":task,"message":"Finish the investigation."})).await.unwrap();
    l.with(&task, |t| t["runs"].as_array_mut().unwrap().last_mut().unwrap()["executedModel"] = json!("claude-haiku-5-5"));
    let result = "Investigation finished: all five bug notes are traced; three are fixed and five issues are still open.";
    l.reply(&task, result, "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    let formal = format!("terminal:{task}:{}:completed", last_run(&l, &task));
    assert_eq!(got[1].0, formal);
    assert!(got[1].1.contains(result), "the result, whole: {}", got[1].1);
    assert!(!got[1].1.contains("already heard") && !got[1].1.contains("Nothing new") && !got[1].1.contains(summary), "no earlier milestone speaks for it: {}", got[1].1);
    assert!(got[1].1.contains("It ran on Haiku 5.5, not Opus 5.5 as started: the provider moved it to a lower model"), "{}", got[1].1);
    // Nothing attests it: the progress reply, the summary in today's list, the task's title or words are no proof.
    assert_eq!(l.w.told_state(&formal).unwrap().as_deref(), Some("pending"));
    assert_eq!(l.w.told_answer(&t3::told::delivery_key(&progress), "Investigation finished.", agent::now_ms(), t3::told::Reached::Played).unwrap(), None, "a reply to the earlier delivery settles nothing more");
    assert_eq!(l.w.told_state(&formal).unwrap().as_deref(), Some("pending"));
    // The relay's context keeps the history, and says a later result is still news.
    let today = l.w.told_summary(agent::now_ms()).unwrap().unwrap();
    assert!(today.contains(summary) && today.contains(&format!("never show that a task result arriving after them reached {}", agent::identity::user())), "{today}");
    assert!(!today.contains("Not heard yet"), "nothing showed the formal result was missed: {today}");
}

/// Bug note 2026-12-15T02-53-07: the same words in two runs are two results. Each goes out whole, and the reply that
/// told one never settles the other.
#[tokio::test]
async fn the_same_result_in_two_runs_is_two_milestones() {
    let l = Lab::new().await;
    l.w.set_self_close(false);
    let task = l.delegate("Nightly check").await;
    let words = "All checks passed; nothing to fix tonight.";
    l.reply(&task, words, "completed");
    l.pass().await;
    l.call("t3_thread_send", json!({"threadId":task,"message":"Check again."})).await.unwrap();
    l.reply(&task, words, "completed");
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_ne!(got[0].0, got[1].0);
    assert!(got.iter().all(|(_, text)| text.contains(words) && !text.contains("Nothing new") && !text.contains("already heard")), "{got:?}");
    l.w.told_answer(&t3::told::delivery_key(&got[0].0), words, agent::now_ms(), t3::told::Reached::Played).unwrap();
    assert_eq!(l.w.told_state(&got[0].0).unwrap().as_deref(), Some("heard"));
    assert_eq!(l.w.told_state(&got[1].0).unwrap().as_deref(), Some("pending"), "the first run's reply is not the second's");
}

/// Bug note 2026-12-15T02-53-07: a result whose reply was NO_REPLY comes back to the relay once, as a result notice
/// of its own with the words that make it say it; never as raw speech, never twice. A silent answer to the re-offer
/// too sends no third notice (no loop): the result is carried forward in the relay's context as not heard yet.
#[tokio::test]
async fn a_silent_reply_brings_the_result_back_once_and_never_loops() {
    let l = Lab::new().await;
    l.w.set_self_close(false);
    l.w.set_reoffers(Some(t3::told::REOFFER_AFTER_MS));
    let task = l.delegate("Bugnotes investigation").await;
    l.reply(&task, "Investigation finished: five issues are still open.", "completed");
    l.pass().await;
    let key = l.deliveries()[0].0.clone();
    assert_eq!(key, format!("terminal:{task}:{}:completed", last_run(&l, &task)), "the result's own milestone");
    // Nothing is offered again while it waits for its reply.
    l.w.heartbeat(&l.p()).await.unwrap();
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    // 02:52:02: NO_REPLY.
    assert!(l.w.told_unheard(&t3::told::delivery_key(&key)).unwrap());
    l.w.heartbeat(&l.p()).await.unwrap();
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    let offer = format!("{key}{}", t3::told::REOFFER);
    assert_eq!(got[1].0, offer);
    assert!(got[1].1.starts_with(&format!("Not heard yet: {} has not heard this result.", agent::identity::user())) && got[1].1.contains("five issues are still open"), "{}", got[1].1);
    assert!(!got[1].1.contains("NO_REPLY") && !got[1].1.contains("[heimdall:"), "{}", got[1].1);
    // Its signal again (a duplicate NO_REPLY, a second pass): the one offer stands.
    l.w.told_unheard(&t3::told::delivery_key(&key)).unwrap();
    l.w.heartbeat(&l.p()).await.unwrap();
    l.w.heartbeat(&l.p()).await.unwrap();
    // The relay is silent on the re-offer too: no third notice; carried forward as not heard yet.
    assert!(l.w.told_unheard(&t3::told::delivery_key(&offer)).unwrap());
    l.w.heartbeat(&l.p()).await.unwrap();
    l.w.heartbeat(&l.p()).await.unwrap();
    assert_eq!(l.deliveries().len(), 2, "{:?}", l.deliveries());
    assert_eq!(l.w.told_state(&key).unwrap().as_deref(), Some("unheard"));
    let context = l.w.told_summary(agent::now_ms()).unwrap().unwrap();
    assert!(context.contains(&format!("Not heard yet by {}", agent::identity::user())), "{context}");
    // The task as said, never T3's internal binding of its title.
    assert!(context.contains(&format!("Task 'Bugnotes investigation' ({task}) completed: Investigation finished: five issues are still open.")) && !context.contains("[heimdall:"), "{context}");
    // A reply to it that plays later settles it, and it leaves the list.
    assert_eq!(l.w.told_answer(&t3::told::delivery_key(&offer), "The investigation finished; five issues are still open.", agent::now_ms(), t3::told::Reached::Played).unwrap(), Some(task.clone()));
    assert_eq!(l.w.told_state(&key).unwrap().as_deref(), Some("heard"));
    assert!(l.w.told_summary(agent::now_ms()).unwrap().is_none_or(|c| !c.contains("Not heard yet")));
}

/// Review of the first fix (15 Dec): a 60-minute timer offered a result again whenever no reply attested it, also one
/// the relay had answered inside a turn that took several inputs (its reply names none of them). Now only an explicit
/// miss brings a result back: with re-offers on and no interval at all, a result nothing showed to be missed is never
/// offered again and never listed as not heard.
#[tokio::test]
async fn a_result_nothing_showed_missed_is_never_offered_again_by_the_clock() {
    let l = Lab::new().await;
    l.w.set_self_close(false);
    l.w.set_reoffers(Some(0));
    let task = l.delegate("Phone worker").await;
    l.reply(&task, "The phone app is built and installed; one crash remains.", "completed");
    l.pass().await;
    let key = l.deliveries()[0].0.clone();
    // Answered inside a multi-input turn, or still on its way: no signal for this delivery.
    assert!(l.w.told_in_flight(&t3::told::delivery_key(&key)).unwrap());
    for _ in 0..3 {
        l.w.heartbeat(&l.p()).await.unwrap();
    }
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    assert_eq!(l.w.told_state(&key).unwrap().as_deref(), Some("pending"));
    assert!(l.w.told_summary(agent::now_ms()).unwrap().is_none_or(|c| !c.contains("Not heard yet")));
    assert!(l.w.restart_notice(true).unwrap().is_none_or(|n| !n.contains("has not reached")), "not listed as owed");
}

/// Review of the first fix (15 Dec): the result was registered only after its delivery returned, so a NO_REPLY that
/// came back during the delivery (a fast relay turn), or after the outbox delivered a notice whose first delivery
/// failed, found nothing and was lost. Now it is registered before it goes: both misses bring it back once; the
/// re-offer missed during its own delivery is carried forward (the relay's context, the restart notice), never a third
/// notice. Toby, 15 Dec: "Hearing Neon finish cleanup cannot count for the phone worker": another worker's played reply
/// settles nothing here.
#[tokio::test]
async fn a_miss_during_the_delivery_or_after_the_outbox_drain_is_never_lost() {
    let l = Lab::new().await;
    l.w.set_self_close(false);
    l.w.set_reoffers(Some(t3::told::REOFFER_AFTER_MS));
    // The phone worker's result plays (no miss); Neon's NO_REPLY comes back while its delivery still runs.
    let phone = l.delegate("Phone worker").await;
    let neon = l.delegate("Neon cleanup").await;
    let (w, mine) = (l.w.clone(), format!("terminal:{neon}:"));
    *l.sink.on_deliver.lock().unwrap() = Some(Box::new(move |id: &str| {
        if id.starts_with(&mine) {
            w.told_unheard(&t3::told::delivery_key(id)).unwrap();
        }
    }));
    l.reply(&phone, "The phone app is installed.", "completed");
    l.reply(&neon, "Cleanup finished: 12 GB freed; two caches are left for you to decide.", "completed");
    l.pass().await;
    let got = l.deliveries();
    let id = |thread: &str| got.iter().find(|(id, _)| id.starts_with(&format!("terminal:{thread}:"))).unwrap().0.clone();
    let (phone_key, neon_key) = (id(&phone), id(&neon));
    assert_eq!((phone_key.clone(), neon_key.clone()), (format!("terminal:{phone}:{}:completed", last_run(&l, &phone)), format!("terminal:{neon}:{}:completed", last_run(&l, &neon))));
    assert_eq!(l.w.told_answer(&t3::told::delivery_key(&phone_key), "The phone app is installed.", agent::now_ms(), t3::told::Reached::Played).unwrap(), Some(phone.clone()));
    assert_eq!(l.w.told_state(&neon_key).unwrap().as_deref(), Some("pending"), "the phone's reply is not Neon's");
    l.w.heartbeat(&l.p()).await.unwrap();
    let offer = format!("{neon_key}{}", t3::told::REOFFER);
    assert_eq!(l.deliveries().iter().filter(|(id, _)| id == &offer).count(), 1, "{:?}", l.deliveries());
    // Its re-offer was missed during its own delivery too: carried forward, no third notice.
    l.w.heartbeat(&l.p()).await.unwrap();
    l.w.heartbeat(&l.p()).await.unwrap();
    assert_eq!(l.deliveries().iter().filter(|(id, _)| id.starts_with(&neon_key)).count(), 2, "{:?}", l.deliveries());
    assert_eq!(l.w.told_state(&neon_key).unwrap().as_deref(), Some("unheard"));
    assert_eq!(l.w.told_state(&phone_key).unwrap().as_deref(), Some("heard"));
    let context = l.w.told_summary(agent::now_ms()).unwrap().unwrap();
    assert!(context.contains(&format!("Task 'Neon cleanup' ({neon}) completed: Cleanup finished: 12 GB freed")) && !context.contains("Phone worker"), "{context}");
    assert!(!context.contains("[heimdall:"), "{context}");
    let restart = l.w.restart_notice(true).unwrap().unwrap();
    assert!(restart.contains("'Neon cleanup'") && restart.contains("has not reached") && !restart.contains("[heimdall:"), "{restart}");

    // A result whose first delivery failed: the outbox delivers it later, and the NO_REPLY then is not lost either.
    l.call("t3_thread_send", json!({"threadId":neon,"message":"Clear the two caches."})).await.unwrap();
    l.reply(&neon, "Both caches are cleared: 3 GB more.", "completed");
    let key = format!("terminal:{neon}:{}:completed", last_run(&l, &neon));
    *l.sink.refuse.lock().unwrap() = Some(key.clone());
    let _ = l.w.scan_all(&l.p()).await;
    assert!(!l.deliveries().iter().any(|(id, _)| id == &key), "refused: it waits in the outbox");
    assert!(l.w.actions.outbox_undelivered().unwrap().contains(&key), "waits in the outbox");
    *l.sink.refuse.lock().unwrap() = None;
    l.w.actions.drain(&l.p()).unwrap(); // the watcher's outbox drain
    l.w.heartbeat(&l.p()).await.unwrap();
    l.w.heartbeat(&l.p()).await.unwrap();
    let got = l.deliveries();
    assert_eq!(got.iter().filter(|(id, _)| id == &key).count(), 1, "{got:?}");
    assert_eq!(got.iter().filter(|(id, _)| id == &format!("{key}{}", t3::told::REOFFER)).count(), 1, "the drained delivery's miss brought it back once: {got:?}");
}

/// Bug note 2026-12-15T02-53-07: a reply cut part-way or that failed to play brings its result back once; the
/// re-offer's reply that plays to its end settles it, also when the relay input was re-filed (`:held`). A reply still
/// on its way (written, queued or held) holds the re-offer back meanwhile.
#[tokio::test]
async fn an_interrupted_reply_is_recovered_once_and_its_played_reoffer_settles_it() {
    let l = Lab::new().await;
    l.w.set_self_close(false);
    l.w.set_reoffers(Some(t3::told::REOFFER_AFTER_MS));
    let task = l.delegate("Report").await;
    l.reply(&task, "The report is written: three findings.", "completed");
    l.pass().await;
    let key = l.deliveries()[0].0.clone();
    let delivery = t3::told::delivery_key(&key);
    // Written and queued: its speech decides, nothing comes back meanwhile.
    assert!(l.w.told_in_flight(&delivery).unwrap());
    l.w.heartbeat(&l.p()).await.unwrap();
    assert_eq!(l.deliveries().len(), 1);
    // Toby talked over it part-way: unheard, offered once more.
    assert!(l.w.told_unheard(&format!("{delivery}:held")).unwrap());
    l.w.heartbeat(&l.p()).await.unwrap();
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    // The re-offer's reply played whole: told, and only that is listed as heard.
    assert_eq!(l.w.told_answer(&t3::told::delivery_key(&got[1].0), "The report is done, with three findings.", agent::now_ms(), t3::told::Reached::Played).unwrap(), Some(task.clone()));
    assert_eq!(l.w.told_state(&key).unwrap().as_deref(), Some("heard"));
    assert!(l.w.told_last_ms(&task).unwrap().is_some());
    l.w.told_unheard(&delivery).unwrap();
    l.w.heartbeat(&l.p()).await.unwrap();
    assert_eq!(l.deliveries().len(), 2, "settled: {:?}", l.deliveries());
}

/// Bug note 2026-12-15T02-53-07: his own quiet (Speaking off, his Stop, another Heimdall, the voice refusing the line)
/// settles a result without it being heard: never offered again, never listed as told. Off (no attesting app, Pi's
/// coalesced notices), nothing is offered again at all.
#[tokio::test]
async fn stopped_reoffer_ignores_a_late_miss_from_the_original() {
    let l = Lab::new().await;
    l.w.set_self_close(false);
    l.w.set_reoffers(Some(t3::told::REOFFER_AFTER_MS));
    let task = l.delegate("Build 52").await;
    l.reply(&task, "Done: the build finished.", "completed");
    l.pass().await;
    let key = l.deliveries()[0].0.clone();
    let first = t3::told::delivery_key(&key);
    assert!(l.w.told_in_flight(&first).unwrap());
    assert!(l.w.told_unheard(&first).unwrap());
    l.w.heartbeat(&l.p()).await.unwrap();
    let retry = t3::told::delivery_key(&l.deliveries()[1].0);
    assert!(l.w.told_in_flight(&retry).unwrap());
    l.w.told_answer(&retry, "Build 52.", agent::now_ms(), t3::told::Reached::ByChoice).unwrap();
    l.w.told_unheard(&first).unwrap();
    l.w.heartbeat(&l.p()).await.unwrap();
    assert_eq!(l.w.told_state(&key).unwrap().as_deref(), Some("quiet"));
    assert_eq!(l.deliveries().len(), 2);
}

#[tokio::test]
async fn quiet_settles_a_result_without_counting_it_heard_and_off_offers_nothing() {
    let l = Lab::new().await;
    l.w.set_self_close(false);
    l.w.set_reoffers(Some(t3::told::REOFFER_AFTER_MS));
    let task = l.delegate("Quiet one").await;
    l.reply(&task, "Done: the cache is cleared.", "completed");
    l.pass().await;
    let key = l.deliveries()[0].0.clone();
    assert_eq!(l.w.told_answer(&t3::told::delivery_key(&key), "Done: the cache is cleared.", agent::now_ms(), t3::told::Reached::ByChoice).unwrap(), Some(task.clone()));
    assert_eq!(l.w.told_state(&key).unwrap().as_deref(), Some("quiet"));
    assert_eq!(l.w.told_last_ms(&task).unwrap(), None, "quiet is never reported as heard");
    assert!(!l.w.told_unheard(&t3::told::delivery_key(&key)).unwrap());
    l.w.heartbeat(&l.p()).await.unwrap();
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    // Off: a silent reply brings nothing back.
    l.w.set_reoffers(None);
    l.call("t3_thread_send", json!({"threadId":task,"message":"And the logs?"})).await.unwrap();
    l.reply(&task, "The logs are clean.", "completed");
    l.pass().await;
    let second = l.deliveries()[1].0.clone();
    assert!(l.w.told_unheard(&t3::told::delivery_key(&second)).unwrap());
    l.w.heartbeat(&l.p()).await.unwrap();
    assert_eq!(l.deliveries().len(), 2, "{:?}", l.deliveries());
    // An unknown delivery (a fold of several inputs, another notice) settles and offers nothing.
    assert_eq!(l.w.told_answer("notice-unknown", "anything", agent::now_ms(), t3::told::Reached::Played).unwrap(), None);
    assert!(!l.w.told_unheard("notice-unknown").unwrap());
}

/// Bug note 2026-12-15T02-53-07: a task that closed itself with its delivered result (its quiet mark keeps the archive
/// from being news) still has its unheard result brought back.
#[tokio::test]
async fn a_task_that_closed_itself_still_has_its_unheard_result_brought_back() {
    let l = Lab::new().await;
    l.w.set_reoffers(Some(t3::told::REOFFER_AFTER_MS));
    let task = l.delegate("Self closing").await;
    l.reply(&task, "Finished: the build is signed.", "completed");
    l.pass().await;
    let key = l.deliveries()[0].0.clone();
    l.pass().await;
    assert!(l.w.told_unheard(&t3::told::delivery_key(&key)).unwrap());
    l.w.heartbeat(&l.p()).await.unwrap();
    assert!(l.deliveries().iter().any(|(id, _)| id == &format!("{key}{}", t3::told::REOFFER)), "{:?}", l.deliveries());
}

/// Review 19 Nov (S1): the killed-command block and the notice it rides in met in the merge, and when the notice's
/// first delivery fails the kill is marked said only once the outbox delivers it (never repeated meanwhile). Since bug
/// note 2026-12-15T02-53-07 the turn that restates what Toby heard goes out as its own result, kill line beside it.
#[tokio::test]
async fn a_killed_command_line_rides_with_its_result_through_a_failed_delivery() {
    const KEYCHAIN: &str = "Overnight the cleanup stalled for about eight hours on a Keychain password prompt nobody could answer; the keychain-safe fix is merged and the night chain now runs without it.";
    let l = Lab::new().await;
    l.w.set_self_close(false);
    let task = l.delegate("Night cleanup").await;
    l.item(&task, "assistant_message", "completed", KEYCHAIN, json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    l.w.told_reply("One thing from the night: I lost about eight hours on a Keychain prompt; the keychain-safe fix is in.", agent::now_ms()).unwrap();
    // The next turn restates it and leaves a bench in the background, which a session restart kills.
    let mut bench = Background::start(l.dir.path(), "bkill19");
    l.call("t3_thread_send", json!({"threadId":task,"message":"Anything else from the night? Run the bench too."})).await.unwrap();
    l.item(&task, "command_execution", "completed", &bench.item("python3 -I bench.py > run.log 2>&1", "bkill19"), json!({}));
    let restated = "The night chain stalled about eight hours on a Keychain password prompt; the keychain-safe fix is merged, the chain now runs without it.";
    l.item(&task, "assistant_message", "completed", restated, json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "the bench runs: {:?}", l.deliveries());
    // Its first delivery fails.
    let run = l.with(&task, |t| t["runs"].as_array().unwrap().last().unwrap()["runId"].as_str().unwrap().to_owned());
    let key = format!("terminal:{task}:{run}:completed");
    *l.sink.refuse.lock().unwrap() = Some(key.clone());
    bench.killed();
    // A pass whose delivery the agent refuses reports the failure; the notice waits in the outbox.
    let _ = l.w.scan_all(&l.p()).await;
    let _ = l.w.scan_all(&l.p()).await;
    assert_eq!(l.deliveries().len(), 1, "refused: {:?}", l.deliveries());
    assert!(l.w.actions.outbox_undelivered().unwrap().contains(&key), "waits in the outbox");
    assert!(!l.deliveries().iter().any(|(id, _)| id.starts_with(&format!("killed:{task}:"))), "not said twice meanwhile: {:?}", l.deliveries());
    // The agent takes it now: the result and the kill line together.
    *l.sink.refuse.lock().unwrap() = None;
    l.w.actions.drain(&l.p()).unwrap(); // the watcher's outbox drain
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    let notice = &got.iter().find(|(id, _)| id.starts_with(&key)).unwrap_or_else(|| panic!("{got:?}")).1;
    assert!(notice.contains(restated) && !notice.contains("Nothing new") && !notice.contains("already heard"), "{notice}");
    assert!(notice.contains("Its background command was killed before it finished") && notice.contains("send it a message to run it again"), "{notice}");
    assert!(!notice.contains("NO_REPLY"), "no closing silence rule (bug note 2026-11-21T20-25-31): {notice}");
    // Said once: no separate kill notice follows.
    l.pass().await;
    let got = l.deliveries();
    assert!(!got.iter().any(|(id, _)| id.starts_with(&format!("killed:{task}:"))), "{got:?}");
    assert_eq!(got.iter().filter(|(_, t)| t.contains("Its background command was killed")).count(), 1, "{got:?}");
}

/// Integration review 21 Nov (F21): the relay acting as the agent is no task, so the background-work guard knew nothing
/// of its commands and a harness move could kill them. `scan_work` reads such a thread's activity into the same record.
#[tokio::test]
async fn a_thread_the_passes_do_not_follow_is_read_for_its_live_work_before_a_move() {
    let l = Lab::new().await;
    l.toby_thread("relay-x", "Heimdall T3 relay", 1);
    l.with("relay-x", |t| t["items"].as_array_mut().unwrap().retain(|i| i["itemId"] != "relay-x:old-bg"));
    assert_eq!(l.w.live_work("relay-x"), None, "nothing known before a look");
    l.item("relay-x", "command_execution", "completed", "$ cargo build --release\nCommand running in background with ID: bgrelay1. Output is being written to: /private/tmp/none/bgrelay1.output. You will be notified when it completes.", json!({}));
    l.w.scan_work("relay-x").await.unwrap();
    let work = l.w.live_work("relay-x");
    assert!(work.as_deref().is_some_and(|w| w.contains("cargo build")), "{work:?}");
    l.item("relay-x", "notification", "completed", "Command \"cargo build --release\" finished", json!({}));
    l.w.scan_work("relay-x").await.unwrap();
    assert_eq!(l.w.live_work("relay-x"), None);
    assert!(l.deliveries().is_empty(), "a scan makes no notice: {:?}", l.deliveries());
}

/// Review r3 (neon B3a): T3 updates a sub-agent's item in place at its first position; the relay's scan reads it again
/// by its id, so one that finished without a "finished" notification no longer holds every move back for good.
#[tokio::test]
async fn the_relays_scan_sees_a_sub_agent_finish_in_place() {
    let l = Lab::new().await;
    l.s.newest_first.store(true, std::sync::atomic::Ordering::Release);
    l.toby_thread("relay-s", "Heimdall T3 relay", 1);
    l.with("relay-s", |t| t["items"].as_array_mut().unwrap().retain(|i| i["itemId"] != "relay-s:old-bg"));
    let agent = l.item("relay-s", "subagent", "running", "", json!({"title":"Reader"}));
    l.w.scan_work("relay-s").await.unwrap();
    assert!(l.w.live_work("relay-s").is_some_and(|w| w.contains("sub-agent 'Reader'")), "{:?}", l.w.live_work("relay-s"));
    l.item("relay-s", "assistant_message", "completed", "Waiting on the reader.", json!({}));
    l.set_item("relay-s", &agent, "completed");
    l.w.scan_work("relay-s").await.unwrap();
    assert_eq!(l.w.live_work("relay-s"), None, "the finished sub-agent no longer holds a move");
}

/// Review r3 (neon B3b): a background command of the relay that finished without a trace (nothing writes its output
/// file any more) is settled by the scan, as a task's finished turn settles it, instead of holding moves for hours.
#[tokio::test]
async fn the_relays_scan_settles_a_finished_background_command() {
    let l = Lab::new().await;
    l.s.newest_first.store(true, std::sync::atomic::Ordering::Release);
    l.toby_thread("relay-b", "Heimdall T3 relay", 1);
    l.with("relay-b", |t| t["items"].as_array_mut().unwrap().retain(|i| i["itemId"] != "relay-b:old-bg"));
    let mut bg = Background::start(l.dir.path(), "bgrelay2");
    l.item("relay-b", "command_execution", "completed", &bg.item("cargo test --workspace", "bgrelay2"), json!({}));
    l.w.scan_work("relay-b").await.unwrap();
    assert!(l.w.live_work("relay-b").is_some_and(|w| w.contains("cargo test")), "running: {:?}", l.w.live_work("relay-b"));
    bg.finish();
    l.w.scan_work("relay-b").await.unwrap();
    assert_eq!(l.w.live_work("relay-b"), None, "finished, though T3 wrote no notification");
}

/// Review r3 (neon B3c): a short relay thread (under `SCAN_BACK` items) is read from its first item in order. Without a
/// position T3 answers newest first, so a command's "finished" was read before the command and it stayed open.
#[tokio::test]
async fn the_relays_first_scan_of_a_short_thread_reads_from_its_start_in_order() {
    let l = Lab::new().await;
    l.s.newest_first.store(true, std::sync::atomic::Ordering::Release);
    l.toby_thread("relay-c", "Heimdall T3 relay", 1);
    l.with("relay-c", |t| t["items"].as_array_mut().unwrap().retain(|i| i["itemId"] != "relay-c:old-bg"));
    l.item("relay-c", "command_execution", "completed", "$ npm run build\nCommand running in background with ID: bgrelay3. Output is being written to: /private/tmp/none/bgrelay3.output. You will be notified when it completes.", json!({}));
    l.item("relay-c", "notification", "completed", "Command \"npm run build\" finished", json!({}));
    l.w.scan_work("relay-c").await.unwrap();
    assert_eq!(l.w.live_work("relay-c"), None, "read in order: the command closed");
    let reads = l.calls("t3_thread_read");
    assert!(reads.iter().filter(|a| a["threadId"] == "relay-c" && a["itemId"].is_null() && a["limit"] != 1).all(|a| a["afterPosition"].is_i64()), "every page names its position: {reads:?}");
}

// ---- fix-rest (review 22 Nov S5, S6, N9) ----

/// S5: T3 says a finished task waits on work of its own that Heimdall recorded nothing of (started before it
/// followed, an awaited background task). It is neither closed, archived nor moved until T3 lets go of it.
#[tokio::test]
async fn work_only_t3_knows_of_keeps_a_task_from_closing_archiving_and_moving() {
    let l = Lab::new().await;
    let task = l.delegate("Crew chart").await;
    l.item(&task, "assistant_message", "completed", "Chart started.", json!({}));
    l.with(&task, |t| t["holds"] = json!([{"kind":"command","description":"render the chart"}]));
    l.end_run(&task, "completed");
    l.pass().await;
    let got = l.deliveries();
    assert!(got.iter().any(|d| d.1.contains("Chart started.") && d.1.contains("render the chart")), "{got:?}");
    assert!(!closed(&l, &task), "not closed");
    assert!(l.w.clear_task(&task).unwrap());
    l.with(&task, |t| t["updatedAt"] = json!(iso(-300)));
    assert!(l.w.archive_cleared().await.unwrap().is_empty() && !closed(&l, &task), "not archived");
    let mv = json!({"tool":"t3_thread_configure","args":{"threadId":task,"modelSelection":{"instanceId":"claudeAgent_claude_code_2","model":"claude-opus-5-5"}}});
    let e = l.call("t3_call", mv).await.unwrap_err().to_string();
    assert!(e.starts_with("MOVE_KILLS_WORK") && e.contains("render the chart"), "{e}");
    assert!(l.calls("t3_thread_configure").is_empty());
    // T3 lets go of it: the cleared task is archived.
    l.with(&task, |t| t["holds"] = json!([]));
    assert_eq!(l.w.archive_cleared().await.unwrap(), vec!["Crew chart".to_string()]);
}

/// a finished task whose provider
/// dropped a tool completion event kept a `kind == "command"` entry from an earlier run in T3's
/// `pendingBackgroundTasks`. Quiet time alone NEVER overrides live/unverified T3-only work (even
/// after 2 hours), nor non-PR monitors, `background_task`, unknown kinds, subagents, earlier-run
/// or unreadable supervised jobs, live watchers, or active cross-project delegated children. Once
/// positively confirmed dead (`CommandProbe::None`) past grace with zero live work, `task_status`
/// reports `done` and `archive_cleared` archives it cleanly.
#[tokio::test]
async fn stale_t3_pending_background_task_archives_and_clears_status_after_quiet_cap() {
    use t3::watchers::{CommandProbe, Watcher};
    let l = Lab::new().await;
    let task = l.delegate("Modernize HeimdallRemote UI").await;
    l.item(&task, "assistant_message", "completed", "Done: Fixed the opaque black strip.", json!({}));
    l.with(&task, |t| {
        t["holds"] = json!([{"taskId": "call_5697886877963570700", "runId": "run:earlier:ordinal:1", "kind": "command", "description": "Ran command"}]);
    });
    l.end_run(&task, "completed");
    l.pass().await;
    assert!(!closed(&l, &task), "fresh T3 hold keeps it open at first");

    // 1. Quiet time alone NEVER overrides genuine long-running T3-only commands: even 2 hours quiet,
    //    both `CommandProbe::Unknown` (default) and `CommandProbe::Live` keep it open and waiting.
    l.with(&task, |t| t["updatedAt"] = json!(iso(-7200)));
    for probe in [CommandProbe::Unknown, CommandProbe::Live] {
        l.w.set_command_probe(Arc::new(move |_, _| probe));
        let st = l.call("task_status", json!({"taskId": task})).await.unwrap();
        assert!(st.contains("waiting on 1 background task"), "{probe:?}: {st}");
        assert!(l.w.archive_cleared().await.unwrap().is_empty() && !closed(&l, &task), "{probe:?}");
    }

    // 2. With `CommandProbe::None`, still respects grace while fresh (30 s quiet).
    l.w.set_command_probe(Arc::new(|_, _| CommandProbe::None));
    l.with(&task, |t| t["updatedAt"] = json!(iso(-30)));
    let status_fresh = l.call("task_status", json!({"taskId": task})).await.unwrap();
    assert!(status_fresh.contains("waiting on 1 background task"), "{status_fresh}");
    assert!(l.w.archive_cleared().await.unwrap().is_empty() && !closed(&l, &task));

    // 3. Past grace (5 min quiet) with `CommandProbe::None`, a live watcher still holds it open.
    let now = agent::now_ms();
    l.w.set_watchers(Arc::new(move |_| vec![Watcher { pid: 9999, start_ms: now - 60_000, name: "python3".into(), app: None }]));
    l.with(&task, |t| t["updatedAt"] = json!(iso(-300)));
    let status_watcher = l.call("task_status", json!({"taskId": task})).await.unwrap();
    assert!(status_watcher.contains("waiting on 1 background task"), "{status_watcher}");
    assert!(l.w.archive_cleared().await.unwrap().is_empty() && !closed(&l, &task));
    l.w.set_watchers(Arc::new(|_| Vec::new()));

    // 4. An active cross-project delegated child blocks BOTH `task_status` override and archival.
    let xproj = "thread:delegated-task:cross-proj-child";
    l.s.threads.lock().unwrap().push(json!({
        "threadId": xproj,
        "projectId": "other-project",
        "title": "Cross-project child",
        "parentThreadId": task,
        "relationshipToParent": "subagent",
        "creationSource": "mcp",
        "provider": "codex",
        "model": "gpt-6.3-astra",
        "archived": false,
        "pending": [],
        "runs": [{"runId": "r-child-1", "ordinal": 1, "status": "running", "startedAt": iso(-10), "completedAt": null}],
        "items": [],
        "updatedAt": iso(-5),
    }));
    let status_child = l.call("task_status", json!({"taskId": task})).await.unwrap();
    assert!(status_child.contains("waiting on 1 background task"), "cross-project child must keep status waiting: {status_child}");
    assert!(l.w.archive_cleared().await.unwrap().is_empty() && !closed(&l, &task));
    // End the cross-project child.
    l.s.threads.lock().unwrap().retain(|t| t["threadId"] != xproj);

    // 5. An earlier-run supervised job with missing/unreadable output (unproved) blocks BOTH `task_status` and archival.
    let tasks_dir = l.dir.path().join("tasks");
    std::fs::create_dir_all(&tasks_dir).unwrap();
    let missing_out = tasks_dir.join("sup-old.output");
    {
        let db = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap();
        db.execute(
            "INSERT INTO supervised(thread,run,id,name,output,log,since_ms) VALUES(?1,'run:earlier:ordinal:1','sup-old','earlier job',?2,NULL,?3)",
            rusqlite::params![task, missing_out.to_string_lossy().as_ref(), agent::now_ms() as i64 - 60_000],
        )
        .unwrap();
    }
    let status_sup = l.call("task_status", json!({"taskId": task})).await.unwrap();
    assert!(status_sup.contains("waiting on 1 background task"), "unproved earlier-run supervised job must hold: {status_sup}");
    assert!(l.w.archive_cleared().await.unwrap().is_empty() && !closed(&l, &task));
    // Prove the supervised job done: now zero live work remains.
    std::fs::write(&missing_out, "exit=0\n").unwrap();

    // 5b. Incomplete pagination in `live_delegated` (>500 active rows) is treated as unknown (never empty).
    {
        let mut threads = l.s.threads.lock().unwrap();
        for i in 0..501 {
            threads.push(json!({
                "threadId": format!("mcp:filler-{i}"),
                "projectId": "other-project",
                "title": format!("Filler {i}"),
                "provider": "codex",
                "model": "gpt-6.3-astra",
                "archived": false,
                "pending": [],
                "runs": [{"runId": format!("r-fill-{i}"), "ordinal": 1, "status": "running", "startedAt": iso(-10), "completedAt": null}],
                "items": [],
                "updatedAt": iso(-5),
            }));
        }
    }
    assert!(l.w.live_delegated(&task).await.is_err(), "truncated 5-page active list must fail closed");
    let status_trunc = l.call("task_status", json!({"taskId": task})).await.unwrap();
    assert!(status_trunc.contains("waiting on 1 background task"), "truncated delegate list must keep waiting: {status_trunc}");
    assert!(l.w.archive_cleared().await.unwrap().is_empty() && !closed(&l, &task));
    l.s.threads.lock().unwrap().retain(|t| !t["threadId"].as_str().unwrap_or("").starts_with("mcp:filler-"));

    // 6. Now `CommandProbe::None`, past grace, zero watchers, zero delegates, supervised proved done:
    //    `task_status` reports `done` and `archive_cleared` archives it cleanly!
    let status_stale = l.call("task_status", json!({"taskId": task})).await.unwrap();
    assert!(status_stale.contains("· done ·") && !status_stale.contains("waiting on 1 background task"), "{status_stale}");
    assert_eq!(l.w.archive_cleared().await.unwrap(), vec!["Modernize HeimdallRemote UI".to_string()]);
    assert!(closed(&l, &task));

    // 7. Non-command kinds (subagent, non-PR monitor, background_task, unknown kind) are NEVER overridden
    //    even with `CommandProbe::None` and 2 hours of quiet.
    for (name, hold) in [
        ("Subagent waiter", json!([{"taskId": "sub-1", "runId": "run:earlier:ordinal:1", "kind": "subagent", "description": "Review"}])),
        ("Monitor waiter", json!([{"taskId": "mon-1", "runId": "run:earlier:ordinal:1", "kind": "monitor", "description": "watch deploy"}])),
        ("BgTask waiter", json!([{"taskId": "bg-1", "runId": "run:earlier:ordinal:1", "kind": "background_task", "description": "Code Mode"}])),
        ("Unknown waiter", json!([{"taskId": "unk-1", "runId": "run:earlier:ordinal:1", "kind": "future_kind", "description": "Future"}])),
    ] {
        let t = l.delegate(name).await;
        l.item(&t, "assistant_message", "completed", "Waiting on work.", json!({}));
        l.with(&t, |row| row["holds"] = hold);
        l.end_run(&t, "completed");
        l.pass().await;
        l.with(&t, |row| row["updatedAt"] = json!(iso(-7200)));
        let st = l.call("task_status", json!({"taskId": t})).await.unwrap();
        assert!(st.contains("waiting on 1 "), "{name}: {st}");
        assert!(l.w.archive_cleared().await.unwrap().is_empty() && !closed(&l, &t), "{name} must not archive");
    }
}

/// S5: the harness engine's guard reads T3's word for a crew or relay thread too.
#[tokio::test]
async fn the_engines_guard_sees_work_only_t3_knows_of() {
    use t3::harness::Port;
    let l = Lab::new().await;
    l.toby_thread("relay-held", "Heimdall T3 relay", 1);
    l.with("relay-held", |t| {
        t["items"].as_array_mut().unwrap().retain(|i| i["itemId"] != "relay-held:old-bg");
        for r in t["runs"].as_array_mut().unwrap() { r["status"] = json!("completed"); }
        t["holds"] = json!([{"kind":"subagent","description":"Reader"}]);
    });
    let mut port = t3::harness::ClientPort::new(&l.w.client, l.dir.path().to_owned(), l.dir.path());
    port.workers = Some(&l.w);
    assert!(port.live_work("relay-held").await.is_some_and(|w| w.contains("Reader")));
    l.with("relay-held", |t| t["holds"] = json!([]));
    assert_eq!(port.live_work("relay-held").await, None);
}

/// S6: the island's check tells a hook-answered card's leftover count from a request no card names.
#[tokio::test]
async fn a_count_is_stale_only_when_every_card_was_answered() {
    let l = Lab::new().await;
    let task = l.delegate("Counted").await;
    let call = "turn-item:provider:claudeAgent:native-item:toolu_S";
    let card = "turn-item:runtime-request:runtime-request%3Aprovider%3AclaudeAgent%3Anative-request%3Atoolu_S%3Ad555";
    l.item(&task, "command_execution", "completed", "$ ls", json!({"itemId":call}));
    l.item(&task, "approval_request", "waiting", "ls", json!({"itemId":card}));
    let row = |n: u64| json!({"threadId":task,"status":"running","pendingRequestCount":n,"updatedAt":format!("look-{n}")});
    assert!(l.w.count_is_stale(&task, &row(1), 1).await.unwrap(), "the hook answered it");
    assert!(!l.w.count_is_stale(&task, &row(2), 2).await.unwrap(), "a second request has no card");
}

/// Re-review R1: a count of one with no card at all (Codex's `auth_refresh` or `dynamic_tool_call`, a card older than
/// the items read) is no leftover.
#[tokio::test]
async fn a_counted_request_without_any_card_is_never_stale() {
    let l = Lab::new().await;
    let task = l.delegate("Cardless").await;
    l.item(&task, "command_execution", "completed", "$ ls", json!({}));
    let row = json!({"threadId":task,"status":"running","pendingRequestCount":1,"updatedAt":"cardless-1"});
    assert!(!l.w.count_is_stale(&task, &row, 1).await.unwrap());
}

/// N9: "moving to …" outlives a restart before the engine's next pass; a retired crewmate's ask goes with it.
#[tokio::test]
async fn an_account_ask_outlives_a_restart_and_ends_with_a_retirement() {
    const TWO: &str = "claudeAgent_claude_code_2";
    let l = Lab::new().await;
    let crew = l.crew();
    let engine = tempfile::tempdir().unwrap();
    let _engine = t3::harness::Harness::open(engine.path());
    l.call("crew_add", json!({"name":"Scout","role":"scouts","message":"Look."})).await.unwrap();
    let thread = l.crew_thread("Scout");
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    l.call("crew_change", json!({"name":"Scout","account":TWO})).await.unwrap();
    // The restart: memory is empty, the store is not.
    t3::harness::drop_move(&thread);
    drop(crew);
    let _crew = l.crew();
    assert_eq!(t3::harness::asked_move(&thread).map(|a| a.instance).as_deref(), Some(TWO));
    l.call("crew_retire", json!({"name":"Scout"})).await.unwrap();
    assert!(t3::harness::asked_move(&thread).is_none());
    let _crew = l.crew();
    assert!(t3::harness::asked_move(&thread).is_none(), "nor after another restart");
}
// ---- end fix-rest ----

/// Bug note 2026-11-22T13-30-45: the main Claude account's login expired, Heimdall moved the relay to Claude code 2 and
/// left the crewmates on the dead account; the one way to move one, crew_change model "claudeAgent_claude_code_2/…",
/// stored a bogus model name. Now an account in front of the model is the account, and a dead sign-in asks every active
/// crewmate and task on that account to follow (`t3::harness::evacuate`), shown by crew_status and kept in history.
#[tokio::test]
async fn a_dead_sign_in_moves_every_crewmate_and_task_on_that_account() {
    const TWO: &str = "claudeAgent_claude_code_2";
    let l = Lab::new().await;
    let crew = l.crew();
    let engine = tempfile::tempdir().unwrap();
    let _engine = t3::harness::Harness::open(engine.path());
    // Asked moves are process-wide and the fake numbers new threads by count (mcp:task-0, …): this test's threads get
    // numbers no other test reaches, so tests running beside it never share an ask.
    for i in 0..700 { l.s.threads.lock().unwrap().push(json!({"threadId":format!("pad-{i}"),"archived":true,"runs":[],"items":[]})); }
    l.call("crew_add", json!({"name":"Social","role":"makes Shorts","message":"Start."})).await.unwrap();
    l.call("crew_add", json!({"name":"Jobs","role":"job search","message":"Start."})).await.unwrap();
    l.call("crew_add", json!({"name":"Later","role":"not started"})).await.unwrap();
    let (social, jobs) = (l.crew_thread("Social"), l.crew_thread("Jobs"));
    let task = l.delegate("Benchmark").await;
    assert_eq!(crew.store.get("Social").unwrap().unwrap().provider.as_deref(), Some("claudeAgent"));
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    // The model string with the account in front: the account moves, the model is stored as a model.
    let moved = l.call("crew_change", json!({"name":"Jobs","model":format!("{TWO}/claude-opus-5-5")})).await.unwrap();
    assert!(moved.contains("moving from") && moved.contains(TWO), "{moved}");
    let m = crew.store.get("Jobs").unwrap().unwrap();
    assert_eq!(m.model, "claude-opus-5-5", "no bogus model name");
    assert_eq!(t3::harness::asked_move(&jobs).map(|a| (a.instance, a.model)), Some((TWO.to_owned(), Some("claude-opus-5-5".to_owned()))));
    assert!(l.call("crew_change", json!({"name":"Jobs","account":"codex","model":format!("{TWO}/claude-opus-5-5")})).await.unwrap_err().to_string().contains("names account"));
    t3::harness::drop_move(&jobs);
    // The sign-in of claudeAgent died: everyone on it follows.
    let lines = t3::harness::evacuate(&l.w, "claudeAgent", TWO, "Claude's sign-in failed", agent::now_ms()).await;
    assert!(lines.iter().any(|x| x.contains("Social")) && lines.iter().any(|x| x.contains("Jobs")) && lines.contains(&format!("task {task}")), "{lines:?}");
    for t in [&social, &jobs, &task] {
        assert_eq!(t3::harness::asked_move(t).map(|a| a.instance).as_deref(), Some(TWO), "{t}");
    }
    assert!(t3::harness::asked_threads().contains(&task), "the engine's pass steps the task");
    let status = l.call("crew_status", json!({})).await.unwrap();
    assert!(status.lines().any(|x| x.starts_with("Social · ") && x.contains(&format!("moving to {}", t3::harness::name(TWO)))), "{status}");
    assert!(crew.store.history_lines("Social", 0, 20).unwrap().iter().any(|h| h.contains("because Claude's sign-in failed")));
    // Asked again (another thread's switch): nothing is asked twice.
    assert!(t3::harness::evacuate(&l.w, "claudeAgent", TWO, "again", agent::now_ms()).await.is_empty());
    // Nobody on another account is touched.
    assert!(t3::harness::evacuate(&l.w, "codex", TWO, "x", agent::now_ms()).await.is_empty());
    for t in [&social, &jobs, &task] { t3::harness::drop_move(t); }
}

/// Review 23 Nov: a dead sign-in's tasks are chosen by where T3 runs each now, not by the account stored when Heimdall
/// started it: a task moved in T3 since is left alone, one stored stale but still on the dead account follows, and the
/// stored account is kept up to date.
#[tokio::test]
async fn a_dead_sign_in_chooses_tasks_by_their_account_in_t3_now() {
    const TWO: &str = "claudeAgent_claude_code_2";
    let l = Lab::new().await;
    let engine = tempfile::tempdir().unwrap();
    let _engine = t3::harness::Harness::open(engine.path());
    // Thread numbers no other test reaches (asked moves are process-wide).
    for i in 0..800 { l.s.threads.lock().unwrap().push(json!({"threadId":format!("pad-{i}"),"archived":true,"runs":[],"items":[]})); }
    let moved = l.delegate("Moved by hand").await;
    let stale = l.delegate("Stored stale").await;
    // T3 moved `moved` to account 2 behind Heimdall's back; Heimdall's record of `stale` says Codex, T3 says claudeAgent.
    for t in l.s.threads.lock().unwrap().iter_mut() {
        if t["threadId"] == moved.as_str() { t["provider"] = json!(TWO); }
    }
    l.w.set_provider(&stale, "codex").unwrap();
    let lines = t3::harness::evacuate(&l.w, "claudeAgent", TWO, "Claude's sign-in failed", agent::now_ms()).await;
    assert!(lines.contains(&format!("task {stale}")), "{lines:?}");
    assert!(!lines.contains(&format!("task {moved}")), "already on account 2 in T3: {lines:?}");
    assert!(t3::harness::asked_move(&moved).is_none());
    // The stored account followed T3: with T3 closed now, the stored record alone still finds `moved` on account 2.
    t3::harness::drop_move(&stale);
    l.s.threads.lock().unwrap().retain(|t| t["threadId"] != moved.as_str());
    let lines = t3::harness::evacuate(&l.w, TWO, "claudeAgent", "x", agent::now_ms()).await;
    assert!(lines.contains(&format!("task {moved}")), "{lines:?}");
    for t in [&moved, &stale] { t3::harness::drop_move(t); }
}

// ---- n1122/misc: a crewmate's account (bug note 2026-11-20T09-01-25) ----

/// 20 Nov: the second Claude account had its weekly quota back and the crew was to move to it first, but crew_change
/// had no account and the crewmate's thread refused t3_thread_configure. Now crew_change takes an account for one
/// crewmate or all; the move is handed to the harness engine (nothing configured here), and crew_status shows each
/// crewmate's account and the move waiting.
#[tokio::test]
async fn crew_change_moves_one_or_all_crewmates_to_an_account_through_the_harness_engine() {
    const TWO: &str = "claudeAgent_claude_code_2";
    let l = Lab::new().await;
    let _crew = l.crew();
    let engine = tempfile::tempdir().unwrap();
    let _engine = t3::harness::Harness::open(engine.path());
    l.call("crew_add", json!({"name":"Hub","role":"runs the social hub","message":"Check the queue."})).await.unwrap();
    l.call("crew_add", json!({"name":"Feed","role":"reads the feedback","message":"Read it."})).await.unwrap();
    let (hub, feed) = (l.crew_thread("Hub"), l.crew_thread("Feed"));
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    let moved = l.call("crew_change", json!({"name":"Hub","account":TWO})).await.unwrap();
    assert!(moved.starts_with("Hub: moving from ") && moved.contains(&format!("to {} ({TWO}) through the harness engine", t3::harness::name(TWO))), "{moved}");
    assert_eq!(t3::harness::asked_move(&hub).map(|a| a.instance).as_deref(), Some(TWO));
    assert!(t3::harness::asked_move(&feed).is_none(), "one crewmate only");
    assert!(l.calls("t3_thread_configure").is_empty() && l.calls("t3_call").is_empty(), "the engine moves it, not crew_change");
    let status = l.call("crew_status", json!({})).await.unwrap();
    assert!(status.starts_with("name · state · role · model · account · since"), "{status}");
    assert!(status.lines().any(|line| line.starts_with("Hub · ") && line.contains(&format!("moving to {}", t3::harness::name(TWO)))), "{status}");
    let one = l.call("crew_status", json!({"name":"Hub"})).await.unwrap();
    assert!(one.contains("\nAccount: ") && one.contains(&format!("moving to {}", t3::harness::name(TWO))), "{one}");
    // All at once; only an account goes with name all.
    let all = l.call("crew_change", json!({"name":"all","account":TWO})).await.unwrap();
    assert_eq!(all.lines().count(), 2, "{all}");
    assert_eq!(t3::harness::asked_move(&feed).map(|a| a.instance).as_deref(), Some(TWO));
    assert!(l.call("crew_change", json!({"name":"all","account":TWO,"model":"claude-sonnet-5-5"})).await.unwrap_err().to_string().contains("only account"));
    assert!(l.call("crew_change", json!({"name":"all"})).await.is_err());
    assert!(l.call("crew_change", json!({"name":"Hub","account":"claude two"})).await.unwrap_err().to_string().contains("provider instance id"));
    // Nothing else changes when the account or its model is wrong.
    assert!(l.call("crew_change", json!({"name":"Hub","account":TWO,"role":"new role","model":"no-such-model"})).await.unwrap_err().to_string().contains("does not offer"));
    assert!(!l.call("crew_status", json!({"name":"Hub"})).await.unwrap().contains("new role"));
    // One without a thread starts on the account it was given.
    l.call("crew_add", json!({"name":"Fresh","role":"starts later"})).await.unwrap();
    let later = l.call("crew_change", json!({"name":"Fresh","account":TWO})).await.unwrap();
    assert!(later.contains("starts on") && later.contains(TWO), "{later}");
    l.call("crew_tell", json!({"name":"Fresh","message":"Begin."})).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"]["instanceId"], TWO);
    // Asks are process-wide and the fake numbers threads from 0 in every lab: tests running beside this one would
    // otherwise see "moving to" on their own first threads.
    for t in [&hub, &feed] { t3::harness::drop_move(t); }
}

// ---- night1126 crew-switchover (bug notes 2026-11-24T08-06-35, 08-09-51, 08-10-45, 09-48-50, 05-42-14) ----

/// The words T3 ended EU4's children's turns with at 08:00 on 24 Nov.
const PAUSED: &str = "Claude usage limit reached. This turn is paused until the 7-day limit resets in 73h 1m.";

/// 24 Nov: claude_code_2 ran out and every delegated child of crewmate EU4 stopped there, while their sub-agent items on
/// EU4's own timeline kept reading "running". Heimdall counted them at work for good: the move waited, crew_status said
/// "waiting on its sub-jobs", and EU4's later reports were held back as turns waiting on sub-agents (09:16 to 09:33,
/// none reached the relay). A child T3 shows failed (its limit's pause), archived or gone has ended; one still running
/// stays open, and so does a sub-agent with no thread of its own.
#[tokio::test]
async fn a_crewmates_children_stopped_on_a_limit_count_as_ended() {
    use t3::harness::Port;
    let l = Lab::new().await;
    let crew = l.crew();
    let data = l.dir.path().to_owned();
    // The harness engine's own look at what a move would kill.
    let mut port = t3::harness::ClientPort::new(&l.w.client, data.clone(), &data);
    port.workers = Some(l.w.as_ref());
    l.call("crew_add", json!({"name":"EU4","role":"rebuilds EU4 in Rust","message":"Start the parity lanes."})).await.unwrap();
    let thread = l.crew_thread("EU4");
    let [sieges, saves, native, live] = ["EU4 R4-3: sieges", "EU4Engine W8-2: saves", "Explore the save format", "EU4 I1: integrator"]
        .map(|t| l.item(&thread, "subagent", "running", "", json!({"title":t})));
    // The archived child's item names its thread (bug note 2026-12-03T22-17-41: a child found nowhere is no longer
    // ended because the parent lists no sub-agent; its own archived thread is the evidence).
    l.with(&thread, |t| { for i in t["items"].as_array_mut().unwrap().iter_mut().filter(|i| i["itemId"] == saves.as_str()) { i["childThreadId"] = json!("child-saves"); } });
    let _ = (&sieges, &saves);
    // Two children stopped on the limit (one archived by hand since, so T3's list leaves it out), one still runs; the
    // provider's own sub-agent has no thread.
    l.sub_thread("child-sieges", "EU4 R4-3: sieges", &thread, "failed", json!([]));
    l.sub_thread("child-saves", "EU4Engine W8-2: saves", &thread, "failed", json!([]));
    l.sub_thread("child-live", "EU4 I1: integrator", &thread, "running", json!([]));
    // (Installed T3 lists no archived thread; the stand-in lists every one, so this one is kept out of its children.)
    l.with("child-saves", |t| { t["archived"] = json!(true); t["relationshipToParent"] = json!("archived-child"); });
    l.reply(&thread, "Four lanes run in sub-agents; I report when they land.", "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    let work = port.live_work(&thread).await.unwrap_or_default();
    assert!(work.contains("EU4 I1: integrator") && work.contains("Explore the save format"), "the live child and the native sub-agent still hold a move: {work}");
    assert!(!work.contains("sieges"), "the stopped child no longer does: {work}");
    // The live child and the native sub-agent end (the archived child ended on its own thread's word above); T3 says
    // the parent's turn is over with no sub-agent among its background work.
    l.set_item(&thread, &live, "completed");
    l.set_item(&thread, &native, "completed");
    l.with(&thread, |t| t["listsBackground"] = json!(true));
    l.new_run(&thread);
    l.item(&thread, "notification", "completed", "Subagent \"EU4 I1: integrator\" finished", json!({}));
    l.reply(&thread, "Units, modifiers and commands are in; the save loads. Report in Reports/eu4-parity.md.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert!(port.live_work(&thread).await.is_none(), "the move goes ahead");
    let got = l.deliveries();
    assert!(got.iter().any(|(id, text)| id.starts_with(&format!("terminal:{thread}")) && text.contains("the save loads")), "EU4's report reaches the relay: {got:?}");
    let status = l.call("crew_status", json!({"name":"EU4"})).await.unwrap();
    assert!(status.contains("the save loads") && !status.contains("waiting on its sub-jobs"), "{status}");
    // The parent's item still reads "running" for the stopped children: a later read does not open them again.
    l.pass().await;
    assert!(port.live_work(&thread).await.is_none());
}

/// Bug note 2026-12-03T22-17-41, replayed from 22:04–22:27 on 3 Dec: crewmate "Heimdall app" started a Claude Code
/// background Agent ("Fix two check-only test flakes") that compiled for 30+ minutes. T3 mirrors such a sub-agent as a
/// thread with no run of its own ("status":"idle","latestRunId":null), and lists it in the parent's
/// pendingBackgroundTasks. Heimdall read the idle mirror as ended every minute, the crew woke the crewmate with "the
/// work you were waiting on has ended", and the crewmate answered "that notice was early" each time. Only the
/// sub-agent's own end (its item closing, its "finished" notification) releases the crewmate now; neither the idle
/// mirror nor T3 leaving the entry out of its background tasks does.
#[tokio::test]
async fn a_crewmates_running_claude_background_agent_is_not_counted_ended() {
    use t3::harness::Port;
    let l = Lab::new().await;
    let crew = l.crew();
    let data = l.dir.path().to_owned();
    let mut port = t3::harness::ClientPort::new(&l.w.client, data.clone(), &data);
    port.workers = Some(l.w.as_ref());
    l.call("crew_add", json!({"name":"App","role":"builds the Heimdall app","message":"Fix the two test flakes."})).await.unwrap();
    let thread = l.crew_thread("App");
    const LABEL: &str = "Fix two check-only test flakes";
    let agent = l.item(&thread, "subagent", "running", "Running cargo test", json!({"title":LABEL,"subagentId":"node:provider:claudeAgent:native-item:task%3Aa69c"}));
    // T3's mirror of the provider's sub-agent: a thread of the parent with no run of its own.
    l.s.threads.lock().unwrap().push(json!({"threadId":"thread:subagent:0929d257","projectId":"p-vault","title":LABEL,"model":"claude-opus-5-5","archived":false,"pending":[],
        "relationshipToParent":"subagent","parentThreadId":thread,"creationSource":"provider","updatedAt":iso(0),"runs":[],"items":[]}));
    let entry = json!([{"taskId":"a69c90b6d5d93eaf6","kind":"subagent","description":LABEL,"childThreadId":"thread:subagent:0929d257"}]);
    l.with(&thread, |t| t["holds"] = entry.clone());
    l.reply(&thread, "A worker is fixing both flakes; I'll wait for its own completion notice.", "completed");
    let early = |l: &Lab| l.sent_to(&thread).iter().filter(|m| m.contains("has ended")).count();
    let reported = |l: &Lab| l.deliveries().iter().filter(|(id, _)| id.starts_with(&format!("terminal:{thread}"))).count();
    for minute in 0..3 {
        l.pass().await;
        l.crew_pass(&crew).await;
        assert_eq!(early(&l), 0, "minute {minute}: no 'has ended' wake while the sub-agent compiles: {:?}", l.sent_to(&thread));
        assert_eq!(reported(&l), 0, "minute {minute}: no early result: {:?}", l.deliveries());
        let work = port.live_work(&thread).await.unwrap_or_default();
        assert!(work.contains(LABEL), "minute {minute}: the sub-agent still holds the crewmate: {work}");
        // The sub-agent's progress line changes on the parent's timeline.
        l.set_item(&thread, &agent, "running");
    }
    // T3 leaves the entry out of the parent's background tasks for a moment: still no word that it ended.
    l.with(&thread, |t| { t["holds"] = json!([]); t["listsBackground"] = json!(true); });
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(early(&l), 0, "{:?}", l.sent_to(&thread));
    assert_eq!(reported(&l), 0, "{:?}", l.deliveries());
    assert!(port.live_work(&thread).await.unwrap_or_default().contains(LABEL));
    // The sub-agent ends: T3 closes its item and starts a turn with its notification; the crewmate reports.
    l.set_item(&thread, &agent, "completed");
    l.new_run(&thread);
    l.item(&thread, "notification", "completed", &format!("Subagent \"{LABEL}\" finished"), json!({}));
    l.reply(&thread, "Both flakes are fixed and committed; the stress runs passed.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert!(port.live_work(&thread).await.is_none(), "nothing holds the crewmate now");
    let got = l.deliveries();
    assert!(got.iter().any(|(id, text)| id.starts_with(&format!("terminal:{thread}")) && text.contains("Both flakes are fixed")), "{got:?}");
    assert_eq!(early(&l), 0, "the notification woke the crewmate; no extra wake: {:?}", l.sent_to(&thread));
}

/// 24 Nov 08:07: T3 refused to move EU4 ("The current session is still running background agents or commands") while
/// its children sat stopped on the spent account; archiving them let the move through (Toby, 08:09). The engine's
/// move archives such children (failed or interrupted, not archived yet) and tries once more; live ones are left.
#[tokio::test]
async fn a_move_t3_refuses_for_stopped_children_archives_them_and_goes_through() {
    use t3::harness::Port;
    const TWO: &str = "claudeAgent_claude_code_2";
    let l = Lab::new().await;
    let _crew = l.crew();
    l.call("crew_add", json!({"name":"EU4","role":"rebuilds EU4 in Rust","message":"Start."})).await.unwrap();
    let thread = l.crew_thread("EU4");
    l.sub_thread("child-a", "EU4 R4-3: sieges", &thread, "failed", json!([]));
    l.sub_thread("child-b", "EU4 W6-3: database", &thread, "failed", json!([]));
    l.sub_thread("child-done", "EU4 W1: recordings", &thread, "completed", json!([]));
    for c in ["child-a", "child-b"] { l.with(c, |t| t["holdsSession"] = json!(true)); }
    l.reply(&thread, PAUSED, "failed");
    let data = l.dir.path().to_owned();
    let mut port = t3::harness::ClientPort::new(&l.w.client, data.clone(), &data);
    port.workers = Some(l.w.as_ref());
    port.configure(&thread, &t3::harness::Selection { instance: TWO.into(), model: "claude-opus-5-5".into() }, None).await.unwrap();
    let archived: Vec<Value> = l.calls("t3_thread_organize").into_iter().filter(|c| c["action"] == "archive").map(|c| c["threadId"].clone()).collect();
    assert_eq!(archived, vec![json!("child-b"), json!("child-a")], "only the stopped children");
    assert_eq!(l.calls("t3_thread_configure").len(), 2, "refused once, then moved");
    assert_eq!(l.with(&thread, |t| t["provider"].clone()), json!(TWO));
    // A live child keeps T3's refusal: nothing of it is archived. Nor a child whose turn failed while its own
    // background command still runs (T3 says "waiting"; a read shows the failed run with t3Status "waiting").
    l.sub_thread("child-live", "EU4 I1: integrator", &thread, "running", json!([]));
    l.with("child-live", |t| t["holdsSession"] = json!(true));
    l.sub_thread("child-busy", "EU4 R6-3: rebels", &thread, "failed", json!([]));
    l.with("child-busy", |t| { t["holdsSession"] = json!(true); t["holds"] = json!([{"taskId":"b1","kind":"command","description":"cargo build"}]); });
    let e = port.configure(&thread, &t3::harness::Selection { instance: "claudeAgent".into(), model: "claude-opus-5-5".into() }, None).await.unwrap_err();
    assert!(e.to_string().contains("running background agents or commands"), "{e}");
    assert!(!l.calls("t3_thread_organize").iter().any(|c| c["threadId"] == "child-live" || c["threadId"] == "child-busy"), "{:?}", l.calls("t3_thread_organize"));
}

/// 24 Nov 08:08: the relay's crew_tell to EU4 went into its thread's queue behind a turn that had failed on the spent
/// account (T3 holds such a queue until the limit resets there); Toby saw "could not send queued message". The message
/// waits in the crewmate's inbox instead, and goes on the first pass after the thread moved to an account with quota.
#[tokio::test]
async fn a_crew_message_behind_a_usage_limit_waits_for_the_move_instead_of_t3s_queue() {
    const TWO: &str = "claudeAgent_claude_code_2";
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"EU4","role":"rebuilds EU4 in Rust","message":"Start."})).await.unwrap();
    let thread = l.crew_thread("EU4");
    l.item(&thread, "error", "completed", PAUSED, json!({}));
    l.reply(&thread, "I was halfway through the siege lane.", "failed");
    l.pass().await;
    let before = l.sent_to(&thread).len();
    let told = l.call("crew_tell", json!({"name":"EU4","message":"Recovery brief: carry on from Reports/eu4-parity.md."})).await.unwrap();
    assert!(told.starts_with("Held for EU4: its last turn stopped on the main Claude account's usage limit"), "{told}");
    l.crew_pass(&crew).await;
    assert_eq!(l.sent_to(&thread).len(), before, "nothing queued behind the dead turn");
    let status = l.call("crew_status", json!({"name":"EU4"})).await.unwrap();
    // (The personal edition's own resume note for the failed turn waits beside it.)
    assert!(status.contains("Inbox: ") && status.contains(" not delivered yet"), "{status}");
    // The engine moves the thread to the other account: the message goes on the next pass.
    l.w.client.call("t3_thread_configure", json!({"threadId":thread,"modelSelection":{"instanceId":TWO,"model":"claude-opus-5-5"}})).await.unwrap();
    l.crew_pass(&crew).await;
    let sent = l.sent_to(&thread);
    assert!(sent.len() > before && sent.iter().any(|m| t3::workers::unmarked(m).ends_with("Recovery brief: carry on from Reports/eu4-parity.md.")), "{sent:?}");
    // Review 26 Nov: an idle crew thread may be archived now; one archived after its turn stopped on a limit is held
    // the same way, not reopened into T3's held queue.
    l.call("crew_add", json!({"name":"Map","role":"draws the map","message":"Start."})).await.unwrap();
    let map = l.crew_thread("Map");
    l.item(&map, "error", "completed", PAUSED, json!({}));
    l.reply(&map, "Half the provinces drawn.", "failed");
    l.pass().await;
    l.with(&map, |t| t["archived"] = json!(true));
    let before_map = l.sent_to(&map).len();
    let told = l.call("crew_tell", json!({"name":"Map","message":"Carry on."})).await.unwrap();
    assert!(told.starts_with("Held for Map:"), "{told}");
    assert_eq!(l.sent_to(&map).len(), before_map, "nothing sent into the archived, limit-stopped thread");
    // A plain failure (no limit) is no hold: a message starts a new turn at once.
    l.call("crew_add", json!({"name":"Docs","role":"keeps the docs","message":"Update the guide."})).await.unwrap();
    let docs = l.crew_thread("Docs");
    l.reply(&docs, "Process exited with code 1", "failed");
    l.pass().await;
    let told = l.call("crew_tell", json!({"name":"Docs","message":"Try again."})).await.unwrap();
    assert!(told.starts_with("Told Docs:"), "{told}");
}

/// 24 Nov 08:08: t3_queue promote_to_steer and cancel on EU4's thread were refused (CREW_THREAD), so a stuck queued
/// message could be neither sent nor taken back. crew_change queued does both through the crew: steer sends queued
/// messages into the running turn, or as a message of its own when no turn runs; cancel takes them back.
#[tokio::test]
async fn crew_change_queued_steers_or_takes_back_a_crewmates_queued_messages() {
    let l = Lab::new().await;
    let _crew = l.crew();
    l.call("crew_add", json!({"name":"EU4","role":"rebuilds EU4 in Rust","message":"Start."})).await.unwrap();
    let thread = l.crew_thread("EU4");
    // A turn runs; a message waits queued behind it.
    let queued = l.queue_run(&thread);
    l.item_in(&thread, &queued, "user_message", "completed", "Also record the AI's turn.", json!({}));
    let out = l.call("crew_change", json!({"name":"EU4","queued":"steer"})).await.unwrap();
    assert_eq!(out, format!("EU4: sent queued run {queued} into its running turn."));
    let promote = l.calls("t3_queue").into_iter().find(|c| c["action"] == "promote_to_steer").unwrap();
    assert_eq!((promote["queuedRunId"].as_str(), promote["targetRunId"].as_str()), (Some(queued.as_str()), Some(format!("run:{thread}:1").as_str())));
    // Taken back.
    let again = l.queue_run(&thread);
    l.item_in(&thread, &again, "user_message", "completed", "Never mind the AI.", json!({}));
    let out = l.call("crew_change", json!({"name":"EU4","queued":"cancel"})).await.unwrap();
    assert_eq!(out, format!("EU4: took back queued run {again}."));
    assert!(l.call("crew_status", json!({"name":"EU4","days":1})).await.unwrap().contains("queued message taken back: Never mind the AI."));
    // No turn runs: the queued message is taken out and sent as a new turn.
    l.set_run(&thread, &format!("run:{thread}:1"), "failed");
    let stuck = l.queue_run(&thread);
    l.item_in(&thread, &stuck, "user_message", "completed", "Recovery brief.", json!({}));
    let out = l.call("crew_change", json!({"name":"EU4","queued":"steer"})).await.unwrap();
    assert!(out.starts_with("EU4: Told EU4: started a turn in its thread."), "{out}");
    assert!(t3::workers::unmarked(l.sent_to(&thread).last().unwrap()).ends_with("Recovery brief."));
    assert_eq!(l.call("crew_change", json!({"name":"EU4","queued":"cancel"})).await.unwrap(), "EU4: nothing is queued on its thread.");
}

/// Toby, 05:41 on 24 Nov, of T3's sidebar: "this is too many", but every idle crew thread refused archiving
/// (CREW_THREAD). An idle crew thread may be archived or settled; crew_tell reopens it when it next has work. One with
/// a turn under way stays the crew's.
#[tokio::test]
async fn an_idle_crew_thread_may_be_archived_and_crew_tell_reopens_it() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Library","role":"runs the Library","message":"Import tonight's batch."})).await.unwrap();
    let thread = l.crew_thread("Library");
    let e = l.call("t3_call", json!({"tool":"t3_thread_organize","args":{"threadId":thread,"action":"archive"}})).await.unwrap_err().to_string();
    assert!(e.starts_with("CREW_THREAD"), "working: {e}");
    l.reply(&thread, "Imported 41 books.", "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    l.call("t3_call", json!({"tool":"t3_thread_organize","args":{"threadId":thread,"action":"archive"}})).await.unwrap();
    assert_eq!(l.with(&thread, |t| t["archived"].clone()), json!(true));
    // A send or a stop of the idle thread still goes through the crew.
    assert!(l.call("t3_call", json!({"tool":"t3_thread_send","args":{"threadId":thread,"message":"psst"}})).await.unwrap_err().to_string().starts_with("CREW_THREAD"));
    let told = l.call("crew_tell", json!({"name":"Library","message":"Fetch the covers."})).await.unwrap();
    assert_eq!(told, "Told Library: reopened its archived thread and started a turn. Its result arrives as a notice.");
    l.reply(&thread, "Both covers fetched.", "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert!(l.deliveries().iter().any(|(id, text)| id.starts_with(&format!("terminal:{thread}")) && text.contains("Both covers fetched")), "{:?}", l.deliveries());
}


// ---- night1130 accounts-routing ----
fn quota(instance: &str, used: f64, error: Option<&str>) -> agent::accounts::AccountQuota {
    use agent::accounts::{AccountQuota, Kind, Window};
    let reset = agent::now_ms() + 86_400_000;
    AccountQuota { instance: instance.into(), kind: Kind::Claude, windows: vec![Window { name: "weekly".into(), used_percent: Some(used), resets_at_ms: Some(reset) }], reached: None, error: error.map(str::to_owned) }
}
const PAST_DUE: &str = "Claude Code can't use your Claude subscription, usually because a payment is past due";

/// Bug note 2026-11-30T09-43-35 (09:43): two Haiku tasks named `claudeAgent`, a stale record and an old reading said
/// the main account was spent (it had 15% left), and both went to Claude code 2, whose payment had lapsed. A named
/// account is always used; a reroute is decided on a fresh reading, which clears the stale record; and an account with
/// a lapsed payment is never the fallback.
#[tokio::test]
async fn a_named_account_is_always_used_and_a_reroute_reads_fresh_quota() {
    use t3::workers::AccountsHook;
    let l = Lab::new().await;
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    // The old reading shows main spent; the fresh one (09:42) shows it at 85%.
    let hook: AccountsHook = Arc::new(|wait| Ok(if wait { vec![quota("claudeAgent", 85.0, None), quota("claudeAgent_claude_code_2", 0.0, None)] } else { vec![quota("claudeAgent", 100.0, None), quota("claudeAgent_claude_code_2", 0.0, None)] }));
    l.w.set_accounts(hook);
    rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap()
        .execute("INSERT INTO spent_accounts VALUES('claudeAgent',?1)", [(agent::now_ms() + 3_600_000) as i64]).unwrap();
    let start = |title: &str, target: Value| json!({"task":"Go.","title":title,"target":target,"path":l.dir.path()});
    let named = l.call("delegate_task", start("Daily feedback check", json!({"model":"claude-haiku-5-5","providerInstanceId":"claudeAgent"}))).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"]["instanceId"], "claudeAgent", "{named}");
    assert!(!named.contains("It runs on"), "{named}");
    // None named: the fresh reading decides, and the stale record goes.
    let open = l.call("delegate_task", start("Promo", json!({"model":"claude-haiku-5-5"}))).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"]["instanceId"], "claudeAgent", "{open}");
    let left: i64 = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap().query_row("SELECT COUNT(*) FROM spent_accounts", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0, "the fresh reading cleared the stale record");
    // Main really spent and account 2's payment lapsed (its quota read says so): never a fallback onto it.
    let hook: AccountsHook = Arc::new(|_| Ok(vec![quota("claudeAgent", 100.0, None), quota("claudeAgent_claude_code_2", 0.0, Some(PAST_DUE))]));
    l.w.set_accounts(hook);
    let third = l.call("delegate_task", start("Third", json!({"model":"claude-haiku-5-5"}))).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"]["instanceId"], "claudeAgent", "{third}");
    assert_eq!(agent::accounts::gone("claudeAgent_claude_code_2", agent::now_ms()).map(|g| g.reason), Some(agent::accounts::GoneReason::Billing), "seen in the reading");
}

/// Toby, 30 Nov 10:05: "only this, that and that sub is available to you ... or you will ask me if you need it". An
/// account off his list is never picked, and naming one is refused with what to do: ask him.
#[tokio::test]
async fn only_allowed_accounts_run_tasks() {
    use t3::workers::AccountsHook;
    let l = Lab::new().await;
    agent::accounts::set_allowed(Some(vec!["claudeAgent".into(), "codex".into()]));
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    // Main spent, account 2 free: still main, the only Claude account allowed.
    let hook: AccountsHook = Arc::new(|_| Ok(vec![quota("claudeAgent", 100.0, None), quota("claudeAgent_claude_code_2", 0.0, None)]));
    l.w.set_accounts(hook);
    let start = |target: Value| json!({"task":"Go.","title":"T","target":target,"path":l.dir.path()});
    l.call("delegate_task", start(json!({"model":"claude-opus-5-5"}))).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"]["instanceId"], "claudeAgent");
    let refused = l.call("delegate_task", start(json!({"model":"claude-opus-5-5","providerInstanceId":"claudeAgent_claude_code_2"}))).await.unwrap_err().to_string();
    assert!(refused.starts_with("ACCOUNT_NOT_ALLOWED:") && refused.contains("ask Toby") && refused.contains("allowed_accounts"), "{refused}");
    assert_eq!(l.calls("t3_thread_launch").len(), 1, "nothing launched");
    // His yes adds it: then it runs there.
    agent::accounts::set_allowed(Some(vec!["claudeAgent".into(), "claudeAgent_claude_code_2".into()]));
    l.call("delegate_task", start(json!({"model":"claude-opus-5-5","providerInstanceId":"claudeAgent_claude_code_2"}))).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"]["instanceId"], "claudeAgent_claude_code_2");
}

/// Bug notes 2026-11-30T09-43-35 and 12-00-06: a task that fails on a lapsed payment moves to an allowed account that
/// answers, the dead account is skipped and told once, and a turn that completes there later brings it back.
#[tokio::test]
async fn a_lapsed_payment_moves_the_task_and_the_account_is_told_once_then_comes_back() {
    use t3::workers::AccountsHook;
    let l = Lab::new().await;
    let told = Arc::new(Mutex::new(Vec::<String>::new()));
    let t = told.clone();
    agent::accounts::set_gone_listener(Arc::new(move |i, g| t.lock().unwrap().push(format!("{i}: {}", g.reason.said()))));
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    let hook: AccountsHook = Arc::new(|_| Ok(vec![quota("claudeAgent", 40.0, None), quota("claudeAgent_claude_code_2", 0.0, None)]));
    l.w.set_accounts(hook);
    let start = |title: &str| json!({"task":"Go.","title":title,"target":{"model":"claude-haiku-5-5","providerInstanceId":"claudeAgent_claude_code_2"},"path":l.dir.path()});
    let id = |out: String| out.split(" as task ").nth(1).unwrap().split(' ').next().unwrap().to_owned();
    let task = id(l.call("delegate_task", start("Goals check")).await.unwrap());
    l.item(&task, "assistant_message", "completed", PAST_DUE, json!({}));
    l.end_run(&task, "failed");
    l.pass().await;
    l.pass().await;
    let configured = l.calls("t3_thread_configure");
    assert_eq!(configured.last().unwrap()["modelSelection"]["instanceId"], "claudeAgent", "{configured:?}");
    let sends = l.calls("t3_thread_send");
    assert!(sends.last().unwrap()["message"].as_str().unwrap().starts_with("Your run stopped because Claude code 2's payment is past due. Heimdall moved this thread to the main Claude account."), "{sends:?}");
    assert!(agent::accounts::gone("claudeAgent_claude_code_2", agent::now_ms()).is_some());
    // A second task named on it is refused clearly, not launched there (review 1130 #2), and told nobody twice.
    let refused = l.call("delegate_task", start("Plan refresh")).await.unwrap_err().to_string();
    assert!(refused.starts_with("ACCOUNT_UNAVAILABLE:") && refused.contains("payment is past due"), "{refused}");
    assert_eq!(told.lock().unwrap().clone(), ["claudeAgent_claude_code_2: its payment is past due"]);
    // Paid again: its recheck is due (`GONE_RECHECK_MS` later), a named task runs there, its turn completes, and the
    // account is back.
    agent::accounts::mark_gone("claudeAgent_claude_code_2", agent::accounts::GoneReason::Billing, PAST_DUE, None, agent::now_ms() - agent::accounts::GONE_RECHECK_MS - 1);
    let third = id(l.call("delegate_task", start("After payment")).await.unwrap());
    l.item(&third, "assistant_message", "completed", "Done.", json!({}));
    l.end_run(&third, "completed");
    l.pass().await;
    assert!(agent::accounts::gone_record("claudeAgent_claude_code_2").is_none(), "it answers again");
}
// ---- end night1130 accounts-routing ----

// ---- night1130 review 1130 #2 ----
/// Review 1130 #2: one account offering the model (named, or the only one) is checked for death like several: a lapsed
/// payment fails clearly with ACCOUNT_UNAVAILABLE and its reason instead of launching there; a named live account is
/// still honoured.
#[tokio::test]
async fn a_single_account_with_a_lapsed_payment_is_refused_not_launched() {
    let l = Lab::new().await;
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    agent::accounts::mark_gone("claudeAgent_claude_code_2", agent::accounts::GoneReason::Billing, PAST_DUE, None, agent::now_ms());
    let start = |target: Value| json!({"task":"Go.","title":"T","target":target,"path":l.dir.path()});
    let refused = l.call("delegate_task", start(json!({"model":"claude-haiku-5-5","providerInstanceId":"claudeAgent_claude_code_2"}))).await.unwrap_err().to_string();
    assert!(refused.starts_with("ACCOUNT_UNAVAILABLE:") && refused.contains("payment is past due"), "{refused}");
    assert_eq!(l.calls("t3_thread_launch").len(), 0, "nothing launched on the dead account");
    // Codex is the only account offering its model; dead on billing, the same refusal.
    agent::accounts::mark_gone("codex", agent::accounts::GoneReason::Billing, "Your subscription has ended.", None, agent::now_ms());
    let refused = l.call("delegate_task", start(json!({"model":"gpt-6-luna"}))).await.unwrap_err().to_string();
    assert!(refused.starts_with("ACCOUNT_UNAVAILABLE:") && refused.contains("payment is past due"), "{refused}");
    assert_eq!(l.calls("t3_thread_launch").len(), 0);
    // A named live account is honoured.
    l.call("delegate_task", start(json!({"model":"claude-haiku-5-5","providerInstanceId":"claudeAgent"}))).await.unwrap();
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"]["instanceId"], "claudeAgent");
}

/// Review 1130 #2: the catalog default (no model named) comes from an account Toby allowed and not seen dead; T3's
/// inherited model gives way when its account is off the list or dead; an account off the list only when nothing on it
/// offers a model, so `selection` refuses it by name.
#[test]
fn the_task_default_comes_from_an_allowed_live_account() {
    use t3::workers::catalog_default;
    agent::accounts::isolate_this_thread();
    let caps = capabilities_one();
    agent::accounts::set_allowed(Some(vec!["codex".into()]));
    assert_eq!(catalog_default(&caps, None), Some(("codex".into(), "gpt-6-luna".into())), "claudeAgent is off the list");
    let mut inherited = caps.clone();
    inherited["inheritedProviderInstanceId"] = json!("claudeAgent");
    inherited["inheritedModel"] = json!("claude-haiku-5-5");
    assert_eq!(catalog_default(&inherited, None), Some(("codex".into(), "gpt-6-luna".into())), "an inherited account off the list gives way");
    agent::accounts::set_allowed(None);
    assert_eq!(catalog_default(&inherited, None), Some(("claudeAgent".into(), "claude-haiku-5-5".into())));
    agent::accounts::mark_gone("claudeAgent", agent::accounts::GoneReason::Billing, PAST_DUE, None, agent::now_ms());
    assert_eq!(catalog_default(&inherited, None), Some(("codex".into(), "gpt-6-luna".into())), "a dead inherited account gives way");
    assert_eq!(catalog_default(&caps, None), Some(("codex".into(), "gpt-6-luna".into())), "a dead first account gives way");
    agent::accounts::set_allowed(Some(vec!["nobody".into()]));
    assert_eq!(catalog_default(&caps, None).map(|d| d.0), Some("codex".into()), "nothing allowed: the first live one, refused by name in selection");
}
// ---- end night1130 review 1130 #2 ----

// ---- night1202 persona-crew (bug note 2026-12-01T22-24-23) ----
/// At 22:22 on 1 Dec crew_add queued "Passport OCR" with "MODEL_AMBIGUOUS: claude-opus-5-5 is offered by claudeAgent and
/// claudeAgent_claude_code_2 and antigravity". A task naming no account goes to the one account really left: a dead or
/// disallowed account never counts, and for a Claude model another harness offering it is no choice to ask about.
/// Only a real choice between allowed, live accounts asks, and names just those.
#[tokio::test]
async fn a_task_naming_no_account_asks_only_between_allowed_live_accounts() {
    let l = Lab::new().await;
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    l.s.antigravity.store(true, std::sync::atomic::Ordering::Release);
    let start = |title: &str, model: &str| json!({"task":"Go.","title":title,"target":{"model":model},"path":l.dir.path()});
    let on = || l.calls("t3_thread_launch").last().unwrap()["modelSelection"]["instanceId"].as_str().unwrap().to_owned();
    // No allowed list, account 2's payment lapsed: the main account, not MODEL_AMBIGUOUS over antigravity.
    agent::accounts::mark_gone("claudeAgent_claude_code_2", agent::accounts::GoneReason::Billing, PAST_DUE, None, agent::now_ms());
    let out = l.call("delegate_task", start("A", "claude-opus-5-5")).await.unwrap();
    assert_eq!(on(), "claudeAgent", "{out}");
    // Toby's list names the main account only: the same, whatever else is live.
    agent::accounts::back("claudeAgent_claude_code_2");
    agent::accounts::set_allowed(Some(vec!["claudeAgent".into()]));
    l.call("delegate_task", start("B", "claude-opus-5-5")).await.unwrap();
    assert_eq!(on(), "claudeAgent");
    // A model only other harnesses offer, both allowed and live: a real choice, which asks and names those two.
    agent::accounts::set_allowed(None);
    let asked = l.call("delegate_task", start("C", "gpt-6-luna")).await.unwrap_err().to_string();
    assert_eq!(asked, "MODEL_AMBIGUOUS: gpt-6-luna is offered by codex and antigravity; set target.providerInstanceId");
    // One of them dead: the other, no question.
    agent::accounts::mark_gone("antigravity", agent::accounts::GoneReason::SignIn, "not signed in", None, agent::now_ms());
    l.call("delegate_task", start("D", "gpt-6-luna")).await.unwrap();
    assert_eq!(on(), "codex");
    // One of them off Toby's list: the same.
    agent::accounts::back("antigravity");
    agent::accounts::set_allowed(Some(vec!["claudeAgent".into(), "antigravity".into()]));
    let out = l.call("delegate_task", start("E", "gpt-6-luna")).await.unwrap();
    assert_eq!(on(), "antigravity", "{out}");
}

/// The note itself: crew_add with Claude Opus beside both Claude accounts and antigravity starts the crewmate at once.
#[tokio::test]
async fn crew_add_starts_on_the_claude_account_beside_another_harness_offering_opus() {
    let l = Lab::new().await;
    let _crew = l.crew();
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    l.s.antigravity.store(true, std::sync::atomic::Ordering::Release);
    let added = l.call("crew_add", json!({"name":"Passport OCR","role":"reads passports","message":"Start."})).await.unwrap();
    assert!(added.contains("Told Passport OCR: started its thread") && !added.contains("MODEL_AMBIGUOUS"), "{added}");
    assert_eq!(l.calls("t3_thread_launch").last().unwrap()["modelSelection"]["instanceId"], "claudeAgent");
}

/// The note's second half: a crewmate whose first message could not start (a real choice of account) gets its account
/// with crew_change, and that message goes at once instead of waiting for its retry or a crew_tell.
#[tokio::test]
async fn crew_change_account_sends_a_thread_less_crewmates_waiting_messages_at_once() {
    let l = Lab::new().await;
    let _crew = l.crew();
    let engine = tempfile::tempdir().unwrap();
    let _engine = t3::harness::Harness::open(engine.path());
    l.s.antigravity.store(true, std::sync::atomic::Ordering::Release);
    let added = l.call("crew_add", json!({"name":"Scan","role":"reads scans","model":"gpt-6-luna","message":"Read the first scan."})).await.unwrap();
    assert!(added.contains("Queued for Scan") && added.contains("MODEL_AMBIGUOUS"), "{added}");
    assert!(l.calls("t3_thread_launch").is_empty());
    let changed = l.call("crew_change", json!({"name":"Scan","account":"antigravity"})).await.unwrap();
    assert!(changed.contains("starts on") && changed.contains("Told Scan: started its thread"), "{changed}");
    let launch = l.calls("t3_thread_launch").pop().unwrap();
    assert_eq!(launch["modelSelection"]["instanceId"], "antigravity");
    assert!(launch["message"].as_str().unwrap().ends_with("The message:\nRead the first scan."), "{launch}");
}
// ---- end night1202 persona-crew ----

/// Bug note 2026-12-15T23-06-43: crew_add, crew_tell and crew_change map `effort` to `thought_level` for
/// Antigravity gemini-4-neon, validate effort before queueing a move, keep model/effort until the move
/// succeeds, and surface move failures on crew_status instead of leaving the crewmate stuck in moving.
#[tokio::test]
async fn crew_neon_maps_effort_to_thought_level_and_surfaces_move_failures() {
    let l = Lab::new().await;
    let _crew = l.crew();
    let engine = tempfile::tempdir().unwrap();
    let _engine = t3::harness::Harness::open(engine.path());
    l.s.antigravity.store(true, std::sync::atomic::Ordering::Release);

    // 1. crew_add on gemini-4-neon with effort="high" launches with thought_level="high".
    let added = l.call("crew_add", json!({"name":"Jarvis dashboard","role":"builds dashboard","model":"gemini-4-neon","effort":"high","message":"Start."})).await.unwrap();
    assert!(added.contains("Told Jarvis dashboard: started its thread"), "{added}");
    let launch = l.calls("t3_thread_launch").pop().unwrap();
    assert_eq!(launch["modelSelection"]["instanceId"], "antigravity");
    assert_eq!(launch["modelSelection"]["model"], "gemini-4-neon");
    assert_eq!(launch["modelSelection"]["options"], json!({"thought_level":"high"}));

    // 2. crew_change updating effort in place on Antigravity gemini-4-neon sends thought_level, not effort.
    let jarvis_thread = l.crew_thread("Jarvis dashboard");
    let changed = l.call("crew_change", json!({"name":"Jarvis dashboard","model":"gemini-4-neon","effort":"xhigh"})).await.unwrap();
    assert!(changed.contains("changed model"), "{changed}");
    let cfg = l.calls("t3_thread_configure").pop().unwrap();
    assert_eq!(cfg["threadId"], jarvis_thread);
    assert_eq!(cfg["modelSelection"]["options"], json!({"thought_level":"xhigh"}));

    // 3. crew_add without message, followed by crew_tell, also launches with thought_level.
    l.call("crew_add", json!({"name":"Neon later","role":"later","model":"gemini-4-neon","effort":"low"})).await.unwrap();
    let told = l.call("crew_tell", json!({"name":"Neon later","message":"Go."})).await.unwrap();
    assert!(told.contains("started its thread"), "{told}");
    let launch2 = l.calls("t3_thread_launch").pop().unwrap();
    assert_eq!(launch2["modelSelection"]["options"], json!({"thought_level":"low"}));

    // 4. crew_change moving an existing thread to antigravity gemini-4-neon:
    //    invalid effort is rejected upfront (no stuck "moving to Antigravity" ask),
    //    valid effort keeps current model/effort until the engine finishes the move,
    //    and a move failure clears the ask and surfaces on crew_status and history.
    l.call("crew_add", json!({"name":"Trainer","role":"training worker","message":"Begin."})).await.unwrap();
    let trainer_thread = l.crew_thread("Trainer");
    let before = l.call("crew_status", json!({"name":"Trainer"})).await.unwrap();
    assert!(before.contains("Model: claude-opus-5-5 medium"), "{before}");

    let err = l.call("crew_change", json!({"name":"Trainer","account":"antigravity","model":"gemini-4-neon","effort":"ultrathink"})).await.unwrap_err().to_string();
    assert!(err.contains("OPTION_INVALID") && err.contains("thought_level"), "{err}");
    assert!(t3::harness::asked_move(&trainer_thread).is_none());

    let moving = l.call("crew_change", json!({"name":"Trainer","account":"antigravity","model":"gemini-4-neon","effort":"high"})).await.unwrap();
    assert!(moving.contains("moving from"), "{moving}");
    assert_eq!(t3::harness::asked_move(&trainer_thread).unwrap().effort.as_deref(), Some("high"));
    let during = l.call("crew_status", json!({"name":"Trainer"})).await.unwrap();
    assert!(during.contains("Model: claude-opus-5-5 medium") && during.contains("moving to Antigravity"), "{during}");

    // Simulate the harness engine reporting a failed move.
    t3::harness::drop_move(&trainer_thread);
    l.w.crew().unwrap().move_failed(&trainer_thread, "antigravity", "T3 rejected option").unwrap();
    let after = l.call("crew_status", json!({"name":"Trainer"})).await.unwrap();
    assert!(!after.contains("moving to Antigravity"), "{after}");
    assert!(after.contains("move to Antigravity failed: T3 rejected option"), "{after}");
    assert!(after.contains("account: could not move to antigravity: T3 rejected option"), "{after}");
    let list = l.call("crew_status", json!({})).await.unwrap();
    assert!(list.lines().any(|line| line.starts_with("Trainer · ") && line.contains("move to Antigravity failed: T3 rejected option")), "{list}");

    // A new move clears the prior error.
    l.call("crew_change", json!({"name":"Trainer","account":"antigravity","model":"gemini-4-neon","effort":"high"})).await.unwrap();
    l.w.crew().unwrap().moved(&trainer_thread, &t3::harness::Selection { instance: "antigravity".into(), model: "gemini-4-neon".into() }, Some("high")).unwrap();
    t3::harness::drop_move(&trainer_thread);
    let done = l.call("crew_status", json!({"name":"Trainer"})).await.unwrap();
    assert!(done.contains("Model: gemini-4-neon high") && done.contains("Account: Antigravity (antigravity)") && !done.contains("failed"), "{done}");
}

// ---- islands1204 ----
/// One line of T3's provider event log for a Claude thread (`t3::session`), at now plus `offset_s`.
fn sdk_line(offset_s: i64, dir: &str, payload: Value) -> String {
    format!("[{}] NTIVE: {}\n", iso(offset_s), json!({"provider":"claudeAgent","kind":"protocol","event":{"direction":dir,"stage":"decoded","payload":payload}}))
}
fn sdk_log(l: &Lab, thread: &str, lines: &[String]) {
    let dir = l.dir.path().join("logs/provider");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("events.{}.log", thread.replace([':', '%'], "-")));
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
    std::io::Write::write_all(&mut f, lines.concat().as_bytes()).unwrap();
}

/// Islands1204 (Toby, 4 Dec 19:17: "We should never have islands disappearing, or tasks not notifying you when they
/// finish"): the Konin task's Claude session answered a background reader's notification with a `result` and at once
/// began the next turn; T3 ended its run ten seconds later and showed nothing pending. Heimdall delivered the progress
/// line ("Then writing the report spec.") as the result and archived the thread, cutting the turn off; the report's
/// path never came. While the session's log shows the turn under way the task works: no notice, no archive. When the
/// turn ends, its own final words (which T3 never recorded) are the result, and then it closes.
#[tokio::test]
async fn a_run_t3_ended_while_its_claude_session_still_works_is_not_the_result() {
    let l = Lab::new().await;
    let task = l.delegate("Konin report").await;
    l.item(&task, "assistant_message", "completed", "Excluding two pay figures that aren't salaries. Then writing the report spec.", json!({}));
    sdk_log(&l, &task, &[
        sdk_line(-20, "incoming", json!({"type":"result","subtype":"success","result":"Three of the four label batches are done. Waiting on the last one."})),
        sdk_line(-19, "incoming", json!({"type":"system","subtype":"init"})),
        sdk_line(-19, "incoming", json!({"type":"system","subtype":"status","status":"requesting"})),
        sdk_line(-5, "incoming", json!({"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]},"parent_tool_use_id":null})),
    ]);
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    assert!(l.deliveries().is_empty(), "mid-turn is no result: {:?}", l.deliveries());
    assert!(!closed(&l, &task), "archiving would close the session mid-turn");
    let status = l.call("task_status", json!({"taskId":task})).await.unwrap();
    assert!(!status.contains("· done"), "{status}");
    // The turn ends with the SDK's own result; T3 records nothing more.
    sdk_log(&l, &task, &[sdk_line(3, "incoming", json!({"type":"result","subtype":"success","result":"The Konin report is at reports/konin-2026-12-04.html."}))]);
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].0.starts_with(&format!("terminal:{task}:")), "{got:?}");
    assert!(got[0].1.contains("reports/konin-2026-12-04.html") && !got[0].1.contains("Then writing the report spec"), "{}", got[0].1);
    assert!(closed(&l, &task), "finished and told: it closes");
}

/// Islands1204: T3 closes a Claude session about 30 s after it ends the run, so the turn it opened no run for is cut
/// off there (the Konin task at 17:09:41 and 19:06:48 on 4 Dec, its shortlist check and report path lost). Heimdall
/// tells the task to carry on, once per cut, instead of sending its last progress line out as the result; the
/// resumed turn's reply is the result.
#[tokio::test]
async fn a_turn_t3_cut_off_by_closing_the_session_is_resumed_not_reported() {
    let l = Lab::new().await;
    let task = l.delegate("Konin shortlist").await;
    l.with(&task, |t| t["runs"].as_array_mut().unwrap().last_mut().unwrap()["startedAt"] = json!(iso(-60)));
    l.item(&task, "assistant_message", "completed", "One reader, batch 4, is still running.", json!({}));
    sdk_log(&l, &task, &[
        sdk_line(-40, "incoming", json!({"type":"result","subtype":"success","result":"One reader, batch 4, is still running."})),
        sdk_line(-40, "incoming", json!({"type":"system","subtype":"init"})),
        sdk_line(-35, "incoming", json!({"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]},"parent_tool_use_id":null})),
        sdk_line(-1, "outgoing", json!({"type":"query.close"})),
    ]);
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    assert!(l.deliveries().is_empty(), "the progress line is no result: {:?}", l.deliveries());
    let sends = l.calls("t3_thread_send");
    assert_eq!(sends.len(), 1, "told to carry on, once: {sends:?}");
    assert!(sends[0]["message"].as_str().unwrap().contains("cut off"), "{sends:?}");
    assert!(!closed(&l, &task));
    // The resumed turn ends with the real result.
    l.item(&task, "assistant_message", "completed", "Four offers survive my read; the shortlist is open.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert!(got.len() == 1 && got[0].1.contains("Four offers survive") && !got[0].1.contains("batch 4"), "{got:?}");
    assert_eq!(l.calls("t3_thread_send").len(), 1, "no second resume");
}

/// Islands1204: background tasks the SDK still lists after its turn ended keep the task open even when T3 lists none
/// (no close that would kill them); a session closed by Heimdall's own archive or quiet for `LIVE_MS` holds nothing.
#[tokio::test]
async fn background_work_the_session_still_holds_keeps_the_task_open() {
    let l = Lab::new().await;
    let task = l.delegate("Konin search").await;
    l.item(&task, "assistant_message", "completed", "The readers are still working.", json!({}));
    sdk_log(&l, &task, &[
        sdk_line(-30, "incoming", json!({"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"a1","description":"Read Konin batch 04"}]})),
        sdk_line(-2, "incoming", json!({"type":"result","subtype":"success","result":"The readers are still working."})),
    ]);
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    assert!(l.deliveries().is_empty() && !closed(&l, &task), "{:?}", l.deliveries());
    // The reader finishes and the session's next turn ends with the result.
    sdk_log(&l, &task, &[
        sdk_line(1, "incoming", json!({"type":"system","subtype":"background_tasks_changed","tasks":[]})),
        sdk_line(1, "incoming", json!({"type":"system","subtype":"init"})),
        sdk_line(2, "incoming", json!({"type":"result","subtype":"success","result":"All 384 Konin ads are read; four are worth your time."})),
    ]);
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert!(got.len() == 1 && got[0].1.contains("four are worth your time"), "{got:?}");
}

/// Bug note 2026-12-04T10-54-28: a crew message sent while the crewmate's turn was still starting was queued by T3
/// as a run of its own; T3 then moved it into the running turn as a steer and marked that queued run cancelled,
/// never started. Heimdall told the relay "T3 cancelled Heimdall's message before it started, so nothing of it ran",
/// though it had run. A message that went into another run is followed there: no cancelled notice, and that run's
/// result answers it.
#[tokio::test]
async fn a_queued_message_t3_moved_into_the_running_turn_is_not_cancelled() {
    let l = Lab::new().await;
    let task = l.delegate("Heimdall app").await;
    let first = format!("run:{task}:1");
    l.call("t3_call", json!({"tool":"t3_thread_send","args":{"threadId":task,"message":"Finish the rename first.","mode":"queue"}})).await.unwrap();
    let queued = format!("run:{task}:2");
    l.pass().await;
    // T3 promotes it: the queued run is cancelled before it started, its message now belongs to the running turn.
    l.with(&task, |t| {
        let at = iso(0);
        let r = t["runs"].as_array_mut().unwrap().iter_mut().find(|r| r["runId"] == queued.as_str()).unwrap();
        r["status"] = json!("cancelled");
        r["completedAt"] = json!(at.clone());
        for i in t["items"].as_array_mut().unwrap().iter_mut().filter(|i| i["runId"] == queued.as_str()) {
            i["runId"] = json!(first.clone());
            i["updatedAt"] = json!(at.clone());
        }
    });
    l.pass().await;
    l.item_in(&task, &first, "assistant_message", "completed", "Rename finished; build staged.", json!({}));
    l.set_run(&task, &first, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert!(!got.iter().any(|(id, text)| id.ends_with(":cancelled") || text.contains("cancelled Heimdall's message")), "{got:?}");
    assert!(got.iter().any(|(id, text)| *id == format!("terminal:{task}:{first}:completed") && text.contains("Rename finished")), "{got:?}");
}
// ---- end islands1204 ----

/// Bug note 2026-12-04T10-54-28 (Toby, 10:54: "you're queuing messages to the work instead of actually steer them"):
/// into a crewmate's running turn a message goes as a steer, and the line says what T3 did with it. A turn that ended
/// meanwhile (T3 refuses the steer) gets the message as a new turn, said so.
#[tokio::test]
async fn a_crew_message_into_a_running_turn_is_a_steer() {
    let l = Lab::new().await;
    let _crew = l.crew();
    l.call("crew_add", json!({"name":"App","role":"builds Heimdall","message":"Start the rename."})).await.unwrap();
    let thread = l.crew_thread("App");
    // Its first turn still runs.
    let told = l.call("crew_tell", json!({"name":"App","message":"Finish the rename, then build."})).await.unwrap();
    assert_eq!(told, "Told App: went into its running turn. Its result arrives as a notice.");
    let sends = l.calls("t3_thread_send");
    assert_eq!(sends.last().unwrap()["mode"], "steer", "{sends:?}");
    // The turn ended between the read and the send: T3 refuses the steer; a new turn takes it.
    l.reply(&thread, "Rename done.", "completed");
    l.pass().await;
    l.with(&thread, |t| {
        let n = t["runs"].as_array().unwrap().len() + 1;
        let run = format!("run:{thread}:{n}");
        t["runs"].as_array_mut().unwrap().push(json!({"runId":run,"ordinal":n,"status":"running","requestedAt":iso(0),"startedAt":iso(0),"completedAt":null}));
    });
    let active = l.with(&thread, |t| t["runs"].as_array().unwrap().last().unwrap()["runId"].clone());
    // Ends before the send lands.
    l.with(&thread, |t| { let r = t["runs"].as_array_mut().unwrap().iter_mut().find(|r| r["runId"] == active).unwrap(); r["status"] = json!("completed"); r["completedAt"] = json!(iso(0)); });
    let told = l.call("crew_tell", json!({"name":"App","message":"Now run the check."})).await.unwrap();
    assert!(told == "Told App: started a turn in its thread. Its result arrives as a notice.", "{told}");
}

/// Islands1204 review: a task that ends waiting on Toby with a background waiter (a `local_bash` task the SDK lists)
/// is finished: its reply goes out at once, and T3 closing the idle session is no cut-off to resume. A close older
/// than the followed run is no cut-off of it either.
#[tokio::test]
async fn a_background_waiter_or_an_old_close_is_not_a_cut_off() {
    let l = Lab::new().await;
    let task = l.delegate("Phone setup").await;
    sdk_log(&l, &task, &[
        // An earlier session's close mid-turn, before this run started.
        sdk_line(-600, "incoming", json!({"type":"system","subtype":"init"})),
        sdk_line(-599, "outgoing", json!({"type":"query.close"})),
    ]);
    l.with(&task, |t| t["runs"].as_array_mut().unwrap().last_mut().unwrap()["startedAt"] = json!(iso(-60)));
    l.item(&task, "assistant_message", "completed", "Switch Developer Mode on; the Mac waits for the phone.", json!({}));
    sdk_log(&l, &task, &[
        sdk_line(-50, "outgoing", json!({"type":"prompt.offer"})),
        sdk_line(-10, "incoming", json!({"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"b1","task_type":"local_bash","description":"wait for the phone"}]})),
        sdk_line(-5, "incoming", json!({"type":"result","subtype":"success","result":"Switch Developer Mode on; the Mac waits for the phone."})),
        sdk_line(-1, "outgoing", json!({"type":"query.close"})),
    ]);
    l.end_run(&task, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert!(got.len() == 1 && got[0].1.contains("Developer Mode"), "{got:?}");
    assert!(l.calls("t3_thread_send").is_empty(), "no resume: {:?}", l.calls("t3_thread_send"));
}

/// Bug note 2026-12-04T20-21-01: the relay's correction four seconds after the send that started a turn went out with
/// no mode, and T3 queued it behind that turn still starting; the same message with mode steer went in. A send with
/// no mode into a thread whose turn is active is a steer; into an idle thread it starts a turn; an explicit mode is
/// kept.
#[tokio::test]
async fn a_send_with_no_mode_into_an_active_turn_is_a_steer() {
    let l = Lab::new().await;
    let task = l.delegate("Konin report v2").await;
    let got = l.call("t3_thread_send", json!({"threadId":task,"message":"Edit v2 in place instead."})).await.unwrap();
    assert!(got.contains("(steered, running)"), "{got}");
    assert_eq!(l.calls("t3_thread_send").last().unwrap()["mode"], "steer");
    let queued = l.call("t3_thread_send", json!({"threadId":task,"message":"Then the map.","mode":"queue"})).await.unwrap();
    assert!(queued.contains("(queued, queued)"), "{queued}");
    // Idle: a new turn, as before.
    let idle = l.delegate("Disk report").await;
    l.item(&idle, "assistant_message", "completed", "Done.", json!({}));
    l.end_run(&idle, "completed");
    l.pass().await;
    let started = l.call("t3_thread_send", json!({"threadId":idle,"message":"One more folder."})).await.unwrap();
    assert!(started.contains("(started,"), "{started}");
}

/// Bug note 2026-12-07T14-32-33: a background command that finished on its own leaves its time, so the next run of the
/// same command gets an estimate once two runs are known; a killed one leaves none and is counted killed after the turn.
#[tokio::test]
async fn finished_background_commands_give_the_next_run_an_estimate_and_kills_are_counted() {
    let l = Lab::new().await;
    l.w.set_self_close(false);
    l.w.set_min_run(0);
    let task = l.delegate("Job search").await;
    let command = "cd /Users/t/Workspace/Projects/JobRadar && jobradar refresh --full > /tmp/r.log 2>&1";
    for (k, id) in ["bjr1", "bjr2"].into_iter().enumerate() {
        if k > 0 {
            l.call("t3_thread_send", json!({"threadId":task,"message":"Refresh again."})).await.unwrap();
        }
        let mut run = Background::start(l.dir.path(), id);
        l.item(&task, "command_execution", "completed", &run.item(command, id), json!({}));
        l.item(&task, "assistant_message", "completed", "The refresh runs in the background.", json!({}));
        l.end_run(&task, "completed");
        l.pass().await;
        assert_eq!(l.w.background_work(&task).unwrap(), 1, "{id} runs");
        assert_eq!(l.w.background_eta(&task, agent::now_ms()).unwrap(), None, "fewer than two past runs: no basis");
        run.finish();
        l.pass().await;
        assert_eq!(l.w.background_work(&task).unwrap(), 0, "{id} finished");
    }
    l.call("t3_thread_send", json!({"threadId":task,"message":"Once more, and score them."})).await.unwrap();
    let mut third = Background::start(l.dir.path(), "bjr3");
    l.item(&task, "command_execution", "completed", &third.item(command, "bjr3"), json!({}));
    l.item(&task, "assistant_message", "completed", "Refreshing.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    let now = agent::now_ms();
    let eta = l.w.background_eta(&task, now).unwrap().expect("two past runs of the same command");
    assert!(eta > now && eta < now + 60_000, "its past runs took moments: {eta} vs {now}");
    // Another command with no history: the job's end is unknown, so nothing is said.
    l.call("t3_thread_send", json!({"threadId":task,"message":"Score them too."})).await.unwrap();
    let mut other = Background::start(l.dir.path(), "bx1");
    l.item(&task, "command_execution", "completed", &other.item("python3 -I score.py", "bx1"), json!({}));
    l.item(&task, "assistant_message", "completed", "Scoring.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    assert_eq!(l.w.background_work(&task).unwrap(), 2);
    assert_eq!(l.w.background_eta(&task, agent::now_ms()).unwrap(), None);
    // Killed (T3 restarted the session): counted after the turn's end, and it leaves no time.
    let before = agent::now_ms();
    third.killed();
    other.killed();
    l.pass().await;
    assert_eq!(l.w.killed_after(&task, before - 1).unwrap(), 2);
    assert_eq!(l.w.killed_after(&task, agent::now_ms() + 1).unwrap(), 0, "a kill before the turn ended is not counted");
    assert_eq!(l.w.background_work(&task).unwrap(), 0);
}

/// Bug note 2026-12-12T19-53-52: Heimdall's messages to the Democracy 4 task, whose session still ran sub-agents, made
/// T3 start turns it failed at once ("Claude is still running background agents or commands, and this model or setting
/// change would end them"), and each came to the relay as "task failed with no reply text". Now the task is not
/// reported failed: the message waits (a later one waits with it) and goes as one message once the work is done.
#[tokio::test]
async fn a_message_t3_refuses_for_running_background_work_waits_and_is_never_a_failure() {
    let l = Lab::new().await;
    l.s.newest_first.store(true, std::sync::atomic::Ordering::Release);
    l.w.set_self_close(false);
    let task = l.delegate("Democracy 4 mod").await;
    l.item(&task, "assistant_message", "completed", "Seven area workers are running; I'll pick this up when they report.", json!({}));
    l.end_run(&task, "completed");
    l.with(&task, |t| { t["holds"] = json!([{"taskId":"a1","kind":"subagent","description":"Engine probes"}]); t["refusesTurns"] = json!(true); });
    l.pass().await;
    let before = l.deliveries().len();
    let sent = l.call("t3_thread_send", json!({"threadId":task,"message":"Toby asks: what's your status?"})).await.unwrap();
    assert!(sent.contains("Sent to thread"), "{sent}");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert!(!got.iter().any(|(_, text)| text.contains("failed")), "a refused turn is no failure: {got:?}");
    assert_eq!(got.len(), before, "{got:?}");
    // A second message waits with the first instead of failing the same way.
    let held = l.call("t3_thread_send", json!({"threadId":task,"message":"And each sub-worker's.","mode":"queue"})).await.unwrap();
    assert!(held.starts_with(&format!("Held for {task}:")), "{held}");
    assert_eq!(l.calls("t3_thread_send").len(), 1, "nothing more goes to T3 while the work runs");
    // The work ends: one message with both, in order.
    l.with(&task, |t| t["holds"] = json!([]));
    l.pass().await;
    let sends = l.calls("t3_thread_send");
    assert_eq!(sends.len(), 2, "{sends:?}");
    let text = sends[1]["message"].as_str().unwrap();
    assert!(text.contains("what's your status?") && text.contains("each sub-worker's") && text.find("status").unwrap() < text.find("sub-worker").unwrap(), "{text}");
    assert!(sends[1]["clientRequestId"].as_str().unwrap().starts_with("heimdall-held-"), "{:?}", sends[1]);
    l.pass().await;
    assert_eq!(l.calls("t3_thread_send").len(), 2, "sent once");
    l.item(&task, "assistant_message", "completed", "Status: all seven workers done.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    let got = l.deliveries();
    assert!(got.iter().any(|(_, t)| t.contains("completed") && t.contains("Status: all seven workers done.")), "{got:?}");
    assert!(!got.iter().any(|(_, text)| text.contains("failed")), "{got:?}");
}

/// Review of fa3ed5fb3 (bug note 2026-12-12T19-53-52): two messages sent before the next pass both made T3 fail a turn;
/// only the newest run was read, so only SECOND was held and FIRST was lost without a word. Both wait, in order, and
/// `task_status` says the task waits for its work, not that it failed.
#[tokio::test]
async fn two_messages_t3_refuses_before_a_pass_both_wait_in_order_and_the_task_is_not_failed() {
    let l = Lab::new().await;
    l.s.newest_first.store(true, std::sync::atomic::Ordering::Release);
    l.w.set_self_close(false);
    let task = l.delegate("Democracy 4 mod").await;
    l.item(&task, "assistant_message", "completed", "Seven area workers are running.", json!({}));
    l.end_run(&task, "completed");
    l.with(&task, |t| { t["holds"] = json!([{"taskId":"a1","kind":"subagent","description":"Engine probes"}]); t["refusesTurns"] = json!(true); });
    l.pass().await;
    l.call("t3_thread_send", json!({"threadId":task,"message":"FIRST"})).await.unwrap();
    l.call("t3_thread_send", json!({"threadId":task,"message":"SECOND"})).await.unwrap();
    l.pass().await;
    l.pass().await;
    let held: i64 = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap().query_row("SELECT COUNT(*) FROM held_sends", [], |r| r.get(0)).unwrap();
    assert_eq!(held, 2, "both refused messages are held");
    let one = l.call("task_status", json!({"taskId":task})).await.unwrap();
    assert!(one.contains("waiting for its background work") && !one.contains("failed") && !one.contains("No reply yet"), "{one}");
    let all = l.call("task_status", json!({})).await.unwrap();
    assert!(all.contains("waiting for its background work") && !all.contains("failed"), "{all}");
    assert!(!l.deliveries().iter().any(|(_, t)| t.contains("failed")), "{:?}", l.deliveries());
    l.with(&task, |t| t["holds"] = json!([]));
    l.pass().await;
    let sends = l.calls("t3_thread_send");
    assert_eq!(sends.len(), 3, "{sends:?}");
    let text = sends[2]["message"].as_str().unwrap();
    assert!(text.contains("FIRST") && text.contains("SECOND") && text.find("FIRST") < text.find("SECOND"), "{text}");
}

/// Review of fa3ed5fb3: T3 refused a resend for work it does not list as pending, so every pass resent, T3 failed the
/// turn and the message was held again with a fresh time: the 6 h limit never came. A refused resend keeps the first
/// hold time and the next one backs off.
#[tokio::test]
async fn a_refused_resend_keeps_its_first_hold_time_and_backs_off() {
    let l = Lab::new().await;
    l.s.newest_first.store(true, std::sync::atomic::Ordering::Release);
    l.w.set_self_close(false);
    let task = l.delegate("Democracy 4 mod").await;
    l.item(&task, "assistant_message", "completed", "Working in the background.", json!({}));
    l.end_run(&task, "completed");
    l.with(&task, |t| { t["refusesTurns"] = json!(true); t["refusesHidden"] = json!(true); });
    l.pass().await;
    l.call("t3_thread_send", json!({"threadId":task,"message":"Status?"})).await.unwrap();
    let db = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap();
    let held_ms = || db.query_row("SELECT MIN(held_ms) FROM held_sends", [], |r| r.get::<_, Option<i64>>(0)).unwrap();
    let mut first = None;
    for _ in 0..6 {
        l.pass().await;
        first = first.or(held_ms());
    }
    assert_eq!(l.calls("t3_thread_send").len(), 2, "one resend, then it backs off: {:?}", l.calls("t3_thread_send"));
    let first = first.expect("the refused message is held");
    assert_eq!(held_ms(), Some(first), "held again with its first hold time");
    // The back-off passes: one more resend, refused again, still with the first time.
    db.execute("UPDATE held_retries SET at_ms=at_ms-180000", []).unwrap();
    l.pass().await;
    l.pass().await;
    assert_eq!(l.calls("t3_thread_send").len(), 3);
    assert_eq!(held_ms(), Some(first));
    // Six hours after the first hold the relay is told it was not delivered.
    db.execute("UPDATE held_sends SET held_ms=held_ms-21700000", []).unwrap();
    l.pass().await;
    assert!(l.deliveries().iter().any(|(_, t)| t.contains("did not get Heimdall's message")), "{:?}", l.deliveries());
    assert_eq!(held_ms(), None);
}

/// Review of fa3ed5fb3 (bug note 2026-12-13T00-19-34): an island may be bound to any T3 thread, and it says "Asks
/// Heimdall" with no card for Toby. A question on a bound thread Heimdall follows no longer (a task it closed that Toby
/// woke in T3) or a direct job it never followed (the relay's own T3 child) reached nobody. It reaches the relay.
/// Toby, 14 Dec 18:10: a bound sub-agent nested under any other thread (here Toby's own) is no job of Heimdall's: its
/// stale binding wakes nothing, and the app drops it (`worker_surface` says nested).
#[tokio::test]
async fn a_question_on_an_island_bound_thread_heimdall_does_not_follow_reaches_the_relay() {
    let l = Lab::new().await;
    l.w.set_self_close(false);
    l.toby_thread("relay", t3::observer::RELAY_TITLES[1], 1);
    let job = "thread:delegated-task:relay-job";
    l.sub_thread(job, "Relay's own job", "relay", "waiting", json!(["req-3"]));
    l.with(job, |t| t["creationSource"] = json!("mcp"));
    let task = l.delegate("Pick a voice").await;
    l.item(&task, "assistant_message", "completed", "Done.", json!({}));
    l.end_run(&task, "completed");
    l.pass().await;
    rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap().execute("UPDATE workers SET archived=1 WHERE thread=?", [&task]).unwrap();
    l.toby_thread("toby", "Toby's research", 1);
    l.sub_thread("child", "Voice probe", "toby", "waiting", json!(["req-2"]));
    l.w.observe_for_tests(&l.p()).await.unwrap();
    l.new_run(&task);
    l.with(&task, |t| { t["runs"].as_array_mut().unwrap().last_mut().unwrap()["status"] = json!("waiting"); t["pending"] = json!(["req-1"]); });
    let asked = |l: &Lab| l.deliveries().iter().filter(|(_, t)| t.contains("request req-1") || t.contains("request req-2")).count();
    l.w.observe_for_tests(&l.p()).await.unwrap();
    assert_eq!(asked(&l), 0, "not bound: Toby sees these threads' cards in T3 himself");
    l.w.set_island_threads(&[task.clone(), "child".into(), job.into()]).unwrap();
    rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap().execute("UPDATE observer_meta SET value=value-60000 WHERE key='last_wake'", []).unwrap();
    l.w.observe_for_tests(&l.p()).await.unwrap();
    l.w.observe_for_tests(&l.p()).await.unwrap();
    let got = l.deliveries();
    assert!(got.iter().any(|(_, t)| t.contains(&format!("[thread {task}, request req-1]"))), "{got:?}");
    assert!(got.iter().any(|(_, t)| t.contains(&format!("[thread {job}, request req-3]"))), "the relay's direct job: {got:?}");
    assert!(!got.iter().any(|(_, t)| t.contains("request req-2")), "a nested sub-agent's stale binding wakes nothing: {got:?}");
    assert_eq!(l.w.worker_surface("child").unwrap(), Some(false));
    assert_eq!(l.w.worker_surface(job).unwrap(), Some(true));
    assert_eq!(l.w.worker_surface(&task).unwrap(), Some(true));
}

#[tokio::test]
async fn island_hold_stops_owned_task_and_survives_reopen_until_explicit_play() {
    let mut l = Lab::new().await;
    let task = l.delegate("Synthetic held task").await;
    assert!(l.w.control_job("foreign", "pause").await.is_err());
    l.w.control_job(&task, "pause").await.unwrap();
    assert_eq!(l.calls("t3_thread_interrupt").len(), 1);
    l.restart_process();
    assert_eq!(l.w.job_hold(&task).unwrap().unwrap().0, "pause");
    assert!(l.w.client.call("t3_thread_send",json!({"threadId":task,"message":"automatic retry"})).await.is_err());
    assert!(l.calls("t3_thread_send").is_empty());
    assert!(l.w.client.call("t3_pending_request_respond",json!({"threadId":task,"requestId":"fixture"})).await.is_err());
    assert!(l.calls("t3_pending_request_respond").is_empty());
    for (name, args) in [
        ("t3_thread_send_attachments", json!({"threadId":task})),
        ("t3_thread_transfer", json!({"action":"merge_back","threadId":"child","targetThreadId":task})),
        ("t3_thread_transfer", json!({"action":"merge_back","threadId":task,"targetThreadId":"parent"})),
    ] {
        let before = l.calls(name).len();
        let err = l.w.client.call(name, args).await.unwrap_err();
        assert!(err.to_string().contains("Job held"), "{err}");
        assert_eq!(l.calls(name).len(), before);
    }
    for (name, action) in [("t3_pending_request", "respond"), ("t3_queue", "promote_to_steer")] {
        let before = l.calls(name).len();
        let err = l.w.client.call(name, json!({"action":action,"threadId":task,"requestId":"fixture"})).await.unwrap_err();
        assert!(err.to_string().contains("Job held"), "{err}");
        assert_eq!(l.calls(name).len(), before);
    }
    l.w.control_job(&task, "stop").await.unwrap();
    l.w.control_job(&task, "play").await.unwrap();
    assert!(l.w.job_hold(&task).unwrap().is_none());
    assert_eq!(l.calls("t3_thread_send").len(), 1);
}

#[tokio::test]
async fn expired_stop_never_sends_or_rechecks_the_retired_run() {
    let l=Lab::new().await;
    let task=l.delegate("Synthetic expiry").await;
    l.w.control_job(&task,"stop").await.unwrap();
    rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap()
        .execute("UPDATE job_holds SET at_ms=at_ms-91000",[]).unwrap();
    l.w.scan_all(&l.p()).await.unwrap();
    assert_eq!(l.w.job_hold(&task).unwrap().unwrap().0,"stopped");
    let reads=l.calls("t3_thread_read").len();
    l.w.scan_all(&l.p()).await.unwrap();
    assert_eq!(l.calls("t3_thread_read").len(),reads);
    assert!(l.w.control_job(&task,"play").await.is_err());
    assert!(l.calls("t3_thread_send").is_empty());
}

#[tokio::test]
async fn expiry_waits_for_the_remote_queue_and_crew_cannot_clear_a_stop() {
    let l = Lab::new().await;
    let _crew = l.crew();
    l.call("crew_add", json!({"name":"Notes","role":"fixture","message":"Start."})).await.unwrap();
    let thread = l.crew_thread("Notes");
    l.w.control_job(&thread, "stop").await.unwrap();
    let queued = l.queue_run(&thread);
    rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap()
        .execute("UPDATE job_holds SET at_ms=at_ms-91000",[]).unwrap();
    l.w.scan_all(&l.p()).await.unwrap();
    assert_eq!(l.w.job_hold(&thread).unwrap().unwrap().0,"stop");
    let err = l.call("crew_change", json!({"name":"Notes","paused":false})).await.unwrap_err();
    assert!(err.to_string().contains("Job held"), "{err}");
    l.with(&thread, |t| {
        t["activeRunId"] = json!(queued);
        t["runs"].as_array_mut().unwrap().last_mut().unwrap()["status"] = json!("running");
    });
    l.w.scan_all(&l.p()).await.unwrap();
    assert!(l.calls("t3_thread_interrupt").iter().any(|a| a["runId"] == queued));
    assert!(l.w.job_hold(&thread).unwrap().is_some());
}

#[tokio::test]
async fn missing_queue_capability_keeps_enforcing_stop_without_a_scan_error() {
    let l = Lab::new().await;
    l.s.without_queue.store(true, std::sync::atomic::Ordering::Release);
    l.w.client.invalidate().await;
    let task = l.delegate("Older server").await;
    l.w.control_job(&task, "stop").await.unwrap();
    rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap()
        .execute("UPDATE job_holds SET at_ms=at_ms-91000", []).unwrap();
    for _ in 0..2 {
        let reads = l.calls("t3_thread_read").len();
        l.w.scan_all(&l.p()).await.unwrap();
        assert!(l.calls("t3_thread_read").len() > reads);
        assert_eq!(l.w.job_hold(&task).unwrap().unwrap().0, "stop");
    }
    assert!(l.calls("t3_thread_send").is_empty());
}

/// Review gap (14 Dec, surfaces): a message Heimdall sends into one of Toby's top-level threads (a watch) makes that
/// thread a direct job for its result and chat once the read before the send proves it top level; nothing else is
/// promoted. A watch is never a relay: not by an older build's cached verdict, not when it is renamed to the relay's
/// exact title, not after a restart, so its own `delegate_task` children stay nested while the relay's job stays
/// direct. A watch that is a sub-agent, and a background call, stay unknown.
#[tokio::test]
async fn a_verified_top_level_watch_is_direct_and_never_a_relay_parent() {
    let mut l = Lab::new().await;
    l.w.set_self_close(false);
    l.toby_thread("relay", t3::observer::RELAY_TITLES[1], 1);
    l.toby_thread("toby", "Toby's research", 1);
    let kid = "thread:delegated-task:command%3Atoby%3Adelegate-task%3A1";
    l.sub_thread(kid, "His helper", "toby", "running", json!([]));
    l.with(kid, |t| t["creationSource"] = json!("mcp"));
    let job = "thread:delegated-task:command%3Arelay%3Adelegate-task%3A1";
    l.sub_thread(job, "Relay's job", "relay", "running", json!([]));
    l.with(job, |t| t["creationSource"] = json!("mcp"));
    let db = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap();
    // An older build's stale cache: Toby's thread taken for a relay, his helper for the relay's job.
    db.execute("INSERT OR REPLACE INTO relay_parents VALUES('toby',1)", []).unwrap();
    db.execute("INSERT OR REPLACE INTO worker_surface(thread,direct,parent,ms) VALUES(?,1,'toby',0)", [kid]).unwrap();
    assert_eq!(l.w.worker_surface("toby").unwrap(), None, "unknown until a send proves it");
    assert_eq!(l.w.worker_surface(kid).unwrap(), Some(true), "the stale verdict, before the watch is known");

    let sent = l.call("t3_thread_send", json!({"threadId":"toby","message":"Carry on.","mode":"auto"})).await.unwrap();
    assert!(sent.starts_with("Sent to thread toby (started"), "{sent}");
    assert_eq!(l.w.worker_surface("toby").unwrap(), Some(true), "a verified top-level watch: direct for result and chat");
    assert_eq!(l.w.worker_surface(kid).unwrap(), Some(false), "the stale relay-job verdict under it is nested now");
    assert_eq!(db.query_row("SELECT relay FROM relay_parents WHERE thread='toby'", [], |r| r.get::<_, bool>(0)).unwrap(), false);
    assert!(!l.w.owns_task("toby").unwrap(), "still Toby's thread for every confirmation rule");

    // Renamed to the relay's exact title: still no relay, on the listing and on the on-demand path.
    l.with("toby", |t| t["title"] = json!(t3::observer::RELAY_TITLES[1]));
    l.w.observe_for_tests(&l.p()).await.unwrap();
    l.pass().await;
    l.w.observe_for_tests(&l.p()).await.unwrap();
    assert_eq!(db.query_row("SELECT relay FROM relay_parents WHERE thread='toby'", [], |r| r.get::<_, bool>(0)).unwrap(), false);
    assert_eq!(l.w.worker_surface("toby").unwrap(), Some(true));
    assert_eq!(l.w.worker_surface(kid).unwrap(), Some(false), "a watch's own child is never the relay's job");
    assert_eq!(l.w.check_worker_surface(job).await.unwrap(), Some(true), "the real relay of the same title keeps its job");
    assert_eq!(l.w.worker_surface("relay").unwrap(), None, "the relay is no job");

    // The stale rows written again, then a restart: the store's repair and the records still decide, reading no T3.
    db.execute("UPDATE relay_parents SET relay=1 WHERE thread='toby'", []).unwrap();
    db.execute("UPDATE worker_surface SET direct=1,parent='toby' WHERE thread=?", [kid]).unwrap();
    l.restart_process();
    let reads = l.calls("t3_thread_read").len();
    assert_eq!(l.w.worker_surface("toby").unwrap(), Some(true));
    assert_eq!(l.w.worker_surface(kid).unwrap(), Some(false));
    assert_eq!(l.w.worker_surface(job).unwrap(), Some(true));
    assert_eq!(l.calls("t3_thread_read").len(), reads, "worker_surface reads no T3");
    assert_eq!(db.query_row("SELECT relay FROM relay_parents WHERE thread='toby'", [], |r| r.get::<_, bool>(0)).unwrap(), false);

    // A watch that is a sub-agent (a provider's own, under his thread) and a background call are never promoted.
    l.toby_thread("t-own", "Toby's other thread", 1);
    l.sub_thread("c-native", "His native helper", "t-own", "completed", json!([]));
    l.call("t3_thread_send", json!({"threadId":"c-native","message":"Carry on.","mode":"auto"})).await.unwrap();
    assert_eq!(l.w.worker_surface("c-native").unwrap(), None, "a nested watch stays unknown");
    l.toby_thread("bg", &format!("{} check", t3::observer::BACKGROUND_TITLE), 1);
    l.call("t3_thread_send", json!({"threadId":"bg","message":"Carry on.","mode":"auto"})).await.unwrap();
    assert_eq!(l.w.worker_surface("bg").unwrap(), None, "a background call is never a direct job");
}

/// 14 Dec 2026 (build output owned): the real task rules, with the user's own ledger rule under them, go above every
/// brief whatever the provider, so a Codex task cleans, claims and reports as a Claude one does.
#[tokio::test]
async fn every_provider_s_task_gets_the_cleanup_and_reply_rules() {
    let l = Lab::new().await;
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(agent::environment::dir(data.path())).unwrap();
    std::fs::write(agent::environment::dir(data.path()).join("task-rules.md"), "- Build-output ledger: `build_outputs.py --owner=\"$T3CODE_THREAD_ID\" claim <absolute path>`.\n").unwrap();
    l.w.set_brief_preamble(&agent::harness::task_preamble(data.path(), &agent::identity::current()));
    for target in [json!({"model":"claude-opus-5-5"}), json!({"providerInstanceId":"codex","model":"gpt-6-luna"})] {
        l.call("delegate_task", json!({"task":"Build it.","title":"Built","target":target,"path":l.dir.path()})).await.unwrap();
        let launch = l.calls("t3_thread_launch").last().unwrap().clone();
        let message = launch["message"].as_str().unwrap().split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(message.contains("Clean only what this task created") && message.contains("own rules below name a build-output ledger")
            && message.contains("its owner is your exact T3 thread id") && message.contains("never delete it another way")
            && message.contains("build_outputs.py --owner=\"$T3CODE_THREAD_ID\" claim") && message.contains("Your final reply is for Heimdall")
            && message.ends_with("--- Build it."), "{}: {message}", launch["modelSelection"]);
    }
}

/// Report Refresh (app `islands/refresh.rs`, 15 Dec): a crewmate's exact delivery goes into its current body only, once
/// per inbox row whatever the repeats, and never starts, replaces or follows a body; the crew's pass leaves its row
/// alone, and a paused crewmate or another thread is refused before any send. Review of 15 Dec: what the crew keeps of it
/// (history, `crew_status`, the Crew island) is the shown summary, never the sent text's key or commands, and the sent
/// text is dropped once delivered; a body no longer there is told apart (`CREW_EXACT_GONE`) from one to respect.
#[tokio::test]
async fn crew_exact_delivery_goes_into_the_current_body_only_once() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Trainer","role":"trains models","message":"Start the run."})).await.unwrap();
    let thread = l.crew_thread("Trainer");
    let launches = l.calls("t3_thread_launch").len();
    let op = "report-refresh:view-x:1";
    let (shown, secret) = ("Refresh of your report 'V10' (/r/v10.html), request 1.", "Refresh request 1. Run: printf key-5ecret > responses/x.json");
    let id = crew.store.queue_exact("Trainer", shown, secret, "agent", op).unwrap();
    assert_eq!(crew.store.queue_exact("Trainer", shown, secret, "agent", op).unwrap(), id, "one row per op");
    let before = l.sent_to(&thread).len();
    let other = crew.deliver_exact(id, "mcp:another-body", &l.p()).await.unwrap_err().to_string();
    assert!(other.starts_with("CREW_EXACT_GONE") && other.contains("no longer Trainer's thread"), "{other}");
    assert_eq!(l.sent_to(&thread).len(), before);
    assert!(crew.store.exact_kept(id).unwrap(), "kept until it goes");
    let told = crew.deliver_exact(id, &thread, &l.p()).await.unwrap();
    assert!(told.starts_with("Told Trainer:") && !told.contains("5ecret"), "{told}");
    assert_eq!(crew.deliver_exact(id, &thread, &l.p()).await.unwrap(), told, "a repeat answers as the first time");
    assert_eq!(l.sent_to(&thread).len(), before + 1);
    assert!(l.sent_to(&thread).last().unwrap().contains(secret), "the body gets the whole message");
    assert!(!crew.store.exact_kept(id).unwrap(), "dropped once delivered");
    // A repeat of the queueing after delivery stores nothing again and sends nothing.
    assert_eq!(crew.store.queue_exact("Trainer", shown, secret, "agent", op).unwrap(), id);
    assert!(!crew.store.exact_kept(id).unwrap());
    assert_eq!(crew.deliver_exact(id, &thread, &l.p()).await.unwrap(), told);
    assert_eq!(l.sent_to(&thread).len(), before + 1);
    // Nothing the crew shows or hands over carries the key or the commands.
    let history = crew.store.history_lines("Trainer", 0, 50).unwrap().join("\n");
    assert!(history.contains("Refresh of your report 'V10'"), "{history}");
    let status = l.call("crew_status", json!({"name":"Trainer"})).await.unwrap();
    let glance = format!("{:?}", crew.glance().unwrap().iter().map(|g| g.last.clone()).collect::<Vec<_>>());
    for seen in [&history, &status, &glance] {
        assert!(!seen.contains("5ecret") && !seen.contains("printf"), "{seen}");
    }
    l.crew_pass(&crew).await;
    assert_eq!(l.sent_to(&thread).len(), before + 1);
    assert_eq!(l.calls("t3_thread_launch").len(), launches, "no body started");
    l.call("crew_change", json!({"name":"Trainer","paused":true})).await.unwrap();
    let id2 = crew.store.queue_exact("Trainer", "Refresh, request 2.", "Refresh request 2.", "agent", "report-refresh:view-x:2").unwrap();
    let paused = crew.deliver_exact(id2, &thread, &l.p()).await.unwrap_err().to_string();
    assert!(paused.starts_with("CREW_EXACT:") && paused.contains("paused"), "{paused}");
    l.crew_pass(&crew).await;
    assert_eq!(l.sent_to(&thread).len(), before + 1, "the pass never takes an exact row");
    assert_eq!(l.calls("t3_thread_launch").len(), launches);
    // An archived body is never reopened for it: refused before a send, as a body no longer there.
    l.call("crew_change", json!({"name":"Trainer","paused":false})).await.unwrap();
    l.with(&thread, |t| t["archived"] = json!(true));
    let archived = crew.deliver_exact(id2, &thread, &l.p()).await.unwrap_err().to_string();
    assert!(archived.starts_with("CREW_EXACT_GONE") && archived.contains("archived"), "{archived}");
    assert_eq!(l.sent_to(&thread).len(), before + 1);
    assert!(l.calls("t3_thread_organize").iter().all(|c| c["action"] != "unarchive"), "never reopened");
}

/// Integrated review, 15 Dec (Report Refresh, app `islands/refresh.rs`): a viewer's Refresh into its owner task is not
/// a worker's completion. A Refresh steered into the running turn leaves that turn's result the task's own, told once;
/// one that starts a turn of its own in the idle task ends as context for the agent (`refresh-turn:`), never a result to
/// say or a told-once milestone, and the task's earlier result stays as it was. Known by the operation id alone.
#[tokio::test]
async fn a_report_refresh_turn_is_never_a_worker_completion_to_say() {
    use agent::notice::NoticeKind;
    let l = Lab::new().await;
    l.w.set_self_close(false);
    let task = l.delegate("V10 report").await;
    let working = last_run(&l, &task);
    let steer = l.w.execute("t3_thread_send", json!({"threadId":task,"message":"Refresh request 1. Run: printf key > responses/x.json"}), "report-refresh:view-x:1", &l.p()).await.unwrap();
    assert!(steer.starts_with(&format!("Sent to thread {task} (steered")), "{steer}");
    assert_eq!(last_run(&l, &task), working, "a steer starts no turn");
    l.reply(&task, "Done: the V10 report is at /r/v10.html; the page was refreshed too.", "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    let result = format!("terminal:{task}:{working}:completed");
    assert_eq!(got[0].0, result, "the running turn's result stays the task's");
    assert_eq!(NoticeKind::classify(&got[0].0, &got[0].1), NoticeKind::Result);
    assert_eq!(l.w.told_state(&result).unwrap().as_deref(), Some("pending"));
    // The idle task: the Refresh starts a turn of its own.
    let sent = l.w.execute("t3_thread_send", json!({"threadId":task,"message":"Refresh request 2. Run: printf key > responses/y.json"}), "report-refresh:view-x:2", &l.p()).await.unwrap();
    assert!(sent.starts_with(&format!("Sent to thread {task} (started")), "{sent}");
    let refresh = last_run(&l, &task);
    assert_ne!(refresh, working);
    l.reply(&task, "Done: refreshed the page and wrote the receipt.", "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[1].0, format!("refresh-turn:{task}:{refresh}:completed"));
    assert_eq!(NoticeKind::classify(&got[1].0, &got[1].1), NoticeKind::Context, "context, never a completion to say");
    assert_eq!(l.w.told_state(&format!("terminal:{task}:{refresh}:completed")).unwrap(), None, "no told-once milestone");
    assert_eq!(l.w.told_state(&result).unwrap().as_deref(), Some("pending"), "the earlier result is untouched");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 2, "once: {:?}", l.deliveries());
}

/// a background-model report action worker launched via `delegate_task` under a
/// `report-refresh:` op ends as quiet `refresh-turn:` context (`NoticeKind::Context`), never waking Heimdall's main relay.
#[tokio::test]
async fn a_background_report_refresh_delegate_ends_as_quiet_context() {
    use agent::notice::NoticeKind;
    let l = Lab::new().await;
    l.w.set_self_close(false);
    let out = l.w.execute(
        "delegate_task",
        json!({"title":"Refresh V13 Live","path":l.dir.path(),"target":{"model":"claude-opus-5-5","options":{"effort":"high"}},"task":"Refresh the V13 report in place."}),
        "report-refresh:view-v13:99",
        &l.p(),
    ).await.unwrap();
    let task = out.split(" as task ").nth(1).unwrap().split(' ').next().unwrap().to_owned();
    let run = last_run(&l, &task);
    l.reply(&task, "Done: refreshed report in place and wrote receipt.", "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("refresh-turn:{task}:{run}:completed"));
    assert_eq!(NoticeKind::classify(&got[0].0, &got[0].1), NoticeKind::Context, "must not wake main relay");
    assert_eq!(l.w.told_state(&format!("terminal:{task}:{run}:completed")).unwrap(), None);
}

#[tokio::test]
async fn recovered_and_runless_report_launches_never_emit_terminal_notices() {
    use std::sync::atomic::Ordering;
    for lost in [true, false] {
        let l = Lab::new().await;
        l.w.set_self_close(false);
        l.s.lose_launch_reply.store(lost, Ordering::Release);
        l.s.omit_launch_run.store(!lost, Ordering::Release);
        let result = l.w.execute(
            "delegate_task",
            json!({"title":"Report","path":l.dir.path(),"target":{"model":"claude-opus-5-5","options":{"effort":"high"}},"task":"Update the report."}),
            "report-refresh:view-report:42", &l.p(),
        ).await;
        assert_eq!(result.is_err(), lost, "{result:?}");
        let task = l.s.threads.lock().unwrap()[0]["threadId"].as_str().unwrap().to_owned();
        let run = last_run(&l, &task);
        l.w.reconcile_launches(&l.p()).await.unwrap();
        l.reply(&task, "Done: report updated.", "completed");
        l.pass().await;
        l.pass().await;
        assert_eq!(l.calls("t3_thread_launch").len(), 1);
        let got = l.deliveries();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, format!("refresh-turn:{task}:{run}:completed"));
        assert_eq!(agent::notice::NoticeKind::classify(&got[0].0, &got[0].1), agent::notice::NoticeKind::Context);
        assert_eq!(l.w.told_state(&format!("terminal:{task}:{run}:completed")).unwrap(), None);
    }
}

/// Integrated review, 15 Dec (Report Refresh into a crewmate's body, `Crew::deliver_exact`): never an assignment. A
/// Refresh steered into the running assignment leaves its result the assignment's, told once and settled; one into the
/// idle body starts a turn of the refresh's own, for the crew's history only, owing nothing, whatever source the
/// caller passed; one steered into a turn the crewmate's schedule started leaves that turn routine.
#[tokio::test]
async fn a_report_refresh_into_a_crewmate_owes_nothing_and_changes_no_turns_source() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Trainer","role":"trains models","message":"Write the V10 report."})).await.unwrap();
    let thread = l.crew_thread("Trainer");
    let assigned = last_run(&l, &thread);
    assert!(crew.store.owes(&thread).unwrap());
    let id = crew.store.queue_exact("Trainer", "Refresh of 'V10', request 1.", "Refresh request 1.", "agent", "report-refresh:view-x:1").unwrap();
    let told = crew.deliver_exact(id, &thread, &l.p()).await.unwrap();
    assert!(told.contains("went into its running turn"), "{told}");
    assert_eq!(last_run(&l, &thread), assigned);
    l.reply(&thread, "Done: the V10 report is at /r/v10.html.", "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("terminal:{thread}:{assigned}:completed"), "the assignment's own result");
    assert!(!crew.store.owes(&thread).unwrap(), "told whole: settled");
    // The idle body: a turn of the refresh's own, the crew's history only.
    let id = crew.store.queue_exact("Trainer", "Refresh of 'V10', request 2.", "Refresh request 2.", "agent", "report-refresh:view-x:2").unwrap();
    let told = crew.deliver_exact(id, &thread, &l.p()).await.unwrap();
    assert!(told.contains("started a turn") && told.ends_with("Its result goes into the crew's history."), "{told}");
    let refresh = last_run(&l, &thread);
    assert_ne!(refresh, assigned);
    assert!(!crew.store.owes(&thread).unwrap(), "a refresh is no assignment");
    l.reply(&thread, "Refreshed the page and wrote the receipt.", "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "the refresh's own turn is no completion to say: {:?}", l.deliveries());
    assert_eq!(l.w.told_state(&format!("terminal:{thread}:{refresh}:completed")).unwrap(), None);
    assert!(crew.store.history_lines("Trainer", 0, 50).unwrap().iter().any(|h| h.contains("Refreshed the page")), "kept in the crew's history");
    // A Refresh steered into the schedule's turn: it stays routine.
    l.call("crew_schedule", json!({"action":"add","name":"Trainer","when":"weekly sun 21:00","message":"Weekly check."})).await.unwrap();
    crew.shift_schedules_for_tests(8 * 86_400_000);
    l.crew_pass(&crew).await;
    let routine = last_run(&l, &thread);
    assert_ne!(routine, refresh, "the schedule started its own turn");
    let id = crew.store.queue_exact("Trainer", "Refresh of 'V10', request 3.", "Refresh request 3.", "agent", "report-refresh:view-x:3").unwrap();
    let told = crew.deliver_exact(id, &thread, &l.p()).await.unwrap();
    assert!(told.contains("went into its running turn"), "{told}");
    l.reply(&thread, "Weekly check: nothing new.", "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "still routine: {:?}", l.deliveries());
    assert_eq!(l.w.told_state(&format!("terminal:{thread}:{routine}:completed")).unwrap(), None);
    assert!(!crew.store.owes(&thread).unwrap());
}

/// Integrated review, 15 Dec (Report Refresh): a Refresh held behind a task's earlier held messages goes with them
/// once, and never after its request closed in the app (`REFRESH_HELD_MS`): a repeat under the same operation, before
/// or after they went, answers as the first time and holds nothing again (it would go twice), and one held past the
/// request's life is dropped, not sent late.
#[tokio::test]
async fn a_report_refresh_is_never_held_twice_nor_sent_after_its_request_closed() {
    let l = Lab::new().await;
    l.s.newest_first.store(true, std::sync::atomic::Ordering::Release);
    l.w.set_self_close(false);
    let task = l.delegate("Democracy 4 mod").await;
    l.item(&task, "assistant_message", "completed", "Seven area workers are running.", json!({}));
    l.end_run(&task, "completed");
    l.with(&task, |t| { t["holds"] = json!([{"taskId":"a1","kind":"subagent","description":"Engine probes"}]); t["refusesTurns"] = json!(true); });
    l.pass().await;
    l.call("t3_thread_send", json!({"threadId":task,"message":"FIRST"})).await.unwrap();
    l.pass().await;
    l.pass().await;
    let db = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap();
    let held = || db.query_row("SELECT COUNT(*) FROM held_sends", [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(held(), 1, "the refused message is held");
    let sends = l.calls("t3_thread_send").len();
    let (lab, thread) = (&l, &task);
    let refresh = |n: u32| async move {
        let op = format!("report-refresh:view-x:{n}");
        lab.w.execute("t3_thread_send", json!({"threadId":thread,"message":format!("Refresh request {n}.")}), &op, &lab.p()).await.unwrap()
    };
    // Held behind it, once whatever the repeats; past the request's life it is dropped, never sent.
    let first = refresh(1).await;
    assert!(first.starts_with(&format!("Held for {task}:")), "{first}");
    assert_eq!(refresh(1).await, first, "a repeat answers as the first time");
    assert_eq!(held(), 2);
    db.execute("UPDATE held_sends SET held_ms=held_ms-1900000 WHERE run='op:report-refresh:view-x:1'", []).unwrap();
    l.pass().await;
    assert_eq!(held(), 1, "the closed request's message is dropped");
    assert_eq!(refresh(1).await, first, "a repeat of it holds nothing again");
    assert_eq!(held(), 1);
    // Another, within its request's life, goes with the held message, once.
    assert!(refresh(2).await.starts_with(&format!("Held for {task}:")));
    assert_eq!(l.calls("t3_thread_send").len(), sends, "nothing more goes to T3 while the work runs");
    l.with(&task, |t| t["holds"] = json!([]));
    l.pass().await;
    let all = l.calls("t3_thread_send");
    assert_eq!(all.len(), sends + 1, "{all:?}");
    let text = all[sends]["message"].as_str().unwrap();
    assert!(text.contains("FIRST") && text.contains("Refresh request 2.") && !text.contains("Refresh request 1."), "{text}");
    // A repeat after it went answers as then: never a second send.
    assert!(refresh(2).await.starts_with(&format!("Held for {task}:")));
    assert_eq!(held(), 0);
    l.pass().await;
    assert_eq!(l.calls("t3_thread_send").len(), sends + 1, "sent once");
    // Mixed with the task's own message, the resend is genuine work: its result is the task's, told once.
    let resent = last_run(&l, &task);
    l.reply(&task, "Status: all seven workers done; page refreshed.", "completed");
    l.pass().await;
    let last = l.deliveries().last().cloned().unwrap();
    assert_eq!(last.0, format!("terminal:{task}:{resent}:completed"), "{last:?}");
    assert_eq!(l.w.told_state(&last.0).unwrap().as_deref(), Some("pending"));
}

/// Integrated review, 15 Dec (independent review): held messages that are all Report Refreshes stay the refreshes'
/// work once resent (a turn of its own, context, no told-once milestone). A Refresh whose own first turn T3 refused was
/// reported sent to the app, which closes it 10 minutes after that send: dropped then, however late the refusal; one
/// held explicitly behind earlier messages lives 30 minutes from its hold.
#[tokio::test]
async fn held_refreshes_alone_resend_quietly_and_a_refused_refresh_expires_with_its_request() {
    use agent::notice::NoticeKind;
    let l = Lab::new().await;
    l.s.newest_first.store(true, std::sync::atomic::Ordering::Release);
    l.w.set_self_close(false);
    let task = l.delegate("V10 report").await;
    l.reply(&task, "Done: the V10 report is at /r/v10.html; data preparation runs on.", "completed");
    l.pass().await;
    l.with(&task, |t| { t["holds"] = json!([{"taskId":"a1","kind":"subagent","description":"V10 preparation"}]); t["refusesTurns"] = json!(true); });
    l.pass().await;
    let db = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap();
    let held = || -> Vec<String> { db.prepare("SELECT run FROM held_sends ORDER BY held_ms,rowid").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap() };
    let (lab, thread) = (&l, &task);
    let refresh = |n: u32| async move {
        let op = format!("report-refresh:view-x:{n}");
        lab.w.execute("t3_thread_send", json!({"threadId":thread,"message":format!("Refresh request {n}.")}), &op, &lab.p()).await.unwrap()
    };
    // Refresh 1 goes (the app hears it went); T3 refuses its turn for the background work: held.
    assert!(refresh(1).await.starts_with(&format!("Sent to thread {task} (started")));
    let refused = last_run(&l, &task);
    l.pass().await;
    l.pass().await;
    assert_eq!(held(), [refused.clone()], "the refused Refresh is held");
    // Refresh 2 waits behind it, explicitly held.
    assert!(refresh(2).await.starts_with(&format!("Held for {task}:")));
    // Eleven minutes later: past the sent one's request, within the held one's.
    db.execute("UPDATE told_refresh SET at_ms=at_ms-660000", []).unwrap();
    db.execute("UPDATE held_sends SET held_ms=held_ms-660000", []).unwrap();
    l.pass().await;
    assert_eq!(held(), ["op:report-refresh:view-x:2".to_owned()], "the refused one closed with its request; the held one waits");
    assert!(refresh(3).await.starts_with(&format!("Held for {task}:")));
    // The work ends: the Refreshes alone go as one turn of their own, the refreshes' work.
    let sends = l.calls("t3_thread_send").len();
    l.with(&task, |t| t["holds"] = json!([]));
    l.pass().await;
    let all = l.calls("t3_thread_send");
    assert_eq!(all.len(), sends + 1, "{all:?}");
    let text = all[sends]["message"].as_str().unwrap();
    assert!(text.contains("Refresh request 2.") && text.contains("Refresh request 3.") && !text.contains("Refresh request 1."), "{text}");
    let resent = last_run(&l, &task);
    let before = l.deliveries().len();
    l.reply(&task, "Done: refreshed the page and wrote both receipts.", "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), before + 1, "{got:?}");
    assert_eq!(got[before].0, format!("refresh-turn:{task}:{resent}:completed"));
    assert_eq!(NoticeKind::classify(&got[before].0, &got[before].1), NoticeKind::Context);
    assert_eq!(l.w.told_state(&format!("terminal:{task}:{resent}:completed")).unwrap(), None);
}

/// Integrated review, 15 Dec: a turn released at its sub-agent hold limit while its own sub-agent still runs, with no
/// finished part in its reply, is progress: an event for the agent, never a result directive or a told-once
/// milestone. When the sub-agent closes and no turn comes to read it, the worker's end is told then, once, as its own
/// milestone.
#[tokio::test]
async fn a_turn_released_at_the_hold_limit_is_progress_and_its_end_is_told_once() {
    use agent::notice::NoticeKind;
    let l = Lab::new().await;
    l.w.set_self_close(false);
    l.w.set_subagent_hold(0);
    let task = l.delegate("Research").await;
    let run = last_run(&l, &task);
    let agent = l.item(&task, "subagent", "running", "", json!({"title":"Reader"}));
    l.reply(&task, "The reader is still going; two findings so far.", "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("progress:{task}:{run}:completed"));
    assert_eq!(NoticeKind::classify(&got[0].0, &got[0].1), NoticeKind::Event, "never a result to say");
    let milestone = format!("terminal:{task}:{run}:completed");
    assert_eq!(l.w.told_state(&milestone).unwrap(), None);
    // The reader closes and T3 starts no turn to read it.
    l.set_item(&task, &agent, "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[1].0, milestone, "the worker's end, as its own milestone");
    assert_eq!(NoticeKind::classify(&got[1].0, &got[1].1), NoticeKind::Result);
    assert!(!got[1].1.contains("still waiting on sub-agent") && got[1].1.contains("two findings so far"), "{}", got[1].1);
    assert_eq!(l.w.told_state(&milestone).unwrap().as_deref(), Some("pending"));
    for _ in 0..3 {
        l.pass().await;
    }
    assert_eq!(l.deliveries().len(), 2, "told once: {:?}", l.deliveries());
}

/// Integrated review, 15 Dec (Report Refresh follow-on): a Refresh's own turn that fails on its sign-in is never
/// retried, moved or resent by Heimdall: its end goes as the refresh's context, once, and nothing more goes to T3.
/// And a quiet Refresh never swallows the task's own outcome: a turn of the task withheld for its sign-in retry, which
/// the next notice carries, makes the Refresh's turn the task's result (told once, carrying it), and the Refresh's send
/// never stands in for the task's retry.
#[tokio::test]
async fn a_report_refresh_turn_is_never_retried_or_moved_and_never_swallows_the_tasks_outcome() {
    use agent::notice::NoticeKind;
    const AUTH: &str = "Failed to authenticate: OAuth session expired and could not be refreshed";
    let l = Lab::new().await;
    l.w.set_self_close(false);
    l.w.set_auth_retry(0);
    let refresh = |task: String, n: u32| {
        let lab = &l;
        async move {
            let op = format!("report-refresh:view-x:{n}");
            lab.w.execute("t3_thread_send", json!({"threadId":task,"message":format!("Refresh request {n}.")}), &op, &lab.p()).await.unwrap()
        }
    };
    // A Refresh's own turn fails on its sign-in: context, no retry.
    let task = l.delegate("V10 report").await;
    l.reply(&task, "Done: the V10 report is at /r/v10.html.", "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    assert!(refresh(task.clone(), 1).await.starts_with(&format!("Sent to thread {task} (started")));
    let run = last_run(&l, &task);
    let sends = l.calls("t3_thread_send").len();
    l.reply(&task, AUTH, "failed");
    for _ in 0..3 {
        l.pass().await;
    }
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[1].0, format!("refresh-turn:{task}:{run}:failed"));
    assert_eq!(NoticeKind::classify(&got[1].0, &got[1].1), NoticeKind::Context);
    assert_eq!(l.calls("t3_thread_send").len(), sends, "no sign-in retry, no resend: {:?}", l.calls("t3_thread_send"));
    assert_eq!(l.w.told_state(&format!("terminal:{task}:{run}:failed")).unwrap(), None);

    // The task's own turn fails on its sign-in (withheld for its retry); a Refresh then starts a turn.
    l.w.set_auth_retry(60 * 60 * 1000);
    let other = l.delegate("Decider launcher").await;
    l.reply(&other, "Training launched.", "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 3, "{:?}", l.deliveries());
    l.new_run(&other);
    l.item(&other, "notification", "completed", "Background activity updated", json!({}));
    l.reply(&other, AUTH, "failed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 3, "a sign-in failure waits for its retry: {:?}", l.deliveries());
    assert!(refresh(other.clone(), 2).await.starts_with(&format!("Sent to thread {other} (started")), "the Refresh is no retry");
    assert!(l.calls("t3_thread_send").iter().all(|c| c["message"] != t3::workers::AUTH_RETRY_MESSAGE));
    let turn = last_run(&l, &other);
    l.reply(&other, "Done: refreshed the page.", "completed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 4, "{got:?}");
    assert_eq!(got[3].0, format!("terminal:{other}:{turn}:completed"), "the task's result, not the refresh's context");
    assert_eq!(NoticeKind::classify(&got[3].0, &got[3].1), NoticeKind::Result);
    assert!(got[3].1.contains(&format!("Earlier turn:\n{AUTH}")) && got[3].1.contains("Last turn:\nDone: refreshed the page."), "{}", got[3].1);
    assert_eq!(l.w.told_state(&got[3].0).unwrap().as_deref(), Some("pending"), "told once");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 4, "once: {:?}", l.deliveries());

    // A Refresh's own turn that carries the task's withheld outcome and itself stops on a usage limit: told as the
    // task's result at once (its reporting), and still never moved to the account with quota or resent (its purpose).
    use agent::accounts::{AccountQuota, Kind, Window};
    let now = agent::now_ms();
    let acct = |instance: &str, used: f64| AccountQuota { instance: instance.into(), kind: Kind::Claude, windows: vec![Window { name: "weekly".into(), used_percent: Some(used), resets_at_ms: Some(now + 3 * 86_400_000) }], reached: None, error: None };
    let reading = vec![acct("claudeAgent", 100.0), acct("claudeAgent_claude_code_2", 0.0)];
    let hook: t3::workers::AccountsHook = Arc::new(move |_wait| Ok(reading.clone()));
    let third = l.delegate("Arsenal benchmark").await;
    l.reply(&third, "Benchmark started.", "completed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 5, "{:?}", l.deliveries());
    l.w.set_accounts(hook);
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    l.new_run(&third);
    l.item(&third, "notification", "completed", "Background activity updated", json!({}));
    l.reply(&third, AUTH, "failed");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 5, "a sign-in failure waits for its retry: {:?}", l.deliveries());
    assert!(refresh(third.clone(), 3).await.starts_with(&format!("Sent to thread {third} (started")));
    let turn = last_run(&l, &third);
    let sends = l.calls("t3_thread_send").len();
    l.reply(&third, "You've hit your weekly limit · resets Nov 19 at 1pm (Europe/Warsaw)", "failed");
    l.pass().await;
    l.pass().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 6, "{got:?}");
    assert_eq!(got[5].0, format!("terminal:{third}:{turn}:failed"), "reported as the task's result");
    assert_eq!(NoticeKind::classify(&got[5].0, &got[5].1), NoticeKind::Result);
    assert!(got[5].1.contains(&format!("Earlier turn:\n{AUTH}")), "{}", got[5].1);
    assert!(l.calls("t3_thread_configure").is_empty(), "a Refresh's turn is never moved: {:?}", l.calls("t3_thread_configure"));
    assert_eq!(l.calls("t3_thread_send").len(), sends, "nor resent: {:?}", l.calls("t3_thread_send"));
    assert_eq!(l.w.told_state(&got[5].0).unwrap().as_deref(), Some("pending"), "the earlier outcome is told once");
    l.pass().await;
    assert_eq!(l.deliveries().len(), 6, "once: {:?}", l.deliveries());
}

/// Integrated review, 15 Dec (Report Refresh into a crewmate, the training report's owner): a Refresh's own turn in a
/// crewmate's body is never retried on its sign-in, never resumed after a failure and never moved on a usage limit,
/// and none of those is news to say. One that carries the crewmate's earlier withheld direct outcome is told as that
/// result, once, settling what was owed, and is still never retried.
#[tokio::test]
async fn a_crewmates_report_refresh_turn_is_never_retried_moved_or_resumed() {
    use agent::accounts::{AccountQuota, Kind, Window};
    use agent::notice::NoticeKind;
    const AUTH: &str = "Failed to authenticate: OAuth session expired and could not be refreshed";
    let l = Lab::new().await;
    let crew = l.crew();
    l.w.set_auth_retry(0);
    l.call("crew_add", json!({"name":"Trainer","role":"trains models","message":"Write the V10 report."})).await.unwrap();
    let thread = l.crew_thread("Trainer");
    l.reply(&thread, "Done: the V10 report is at /r/v10.html.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    assert!(!crew.store.owes(&thread).unwrap());
    let (lab, c, th) = (&l, &crew, &thread);
    let refresh = |n: u32| async move {
        let id = c.store.queue_exact("Trainer", &format!("Refresh of 'V10', request {n}."), &format!("Refresh request {n}."), "agent", &format!("report-refresh:view-x:{n}")).unwrap();
        c.deliver_exact(id, th, &lab.p()).await.unwrap()
    };
    let settle = || async move {
        for _ in 0..3 {
            lab.pass().await;
            lab.crew_pass(c).await;
        }
    };
    // Its sign-in fails: no retry, nothing said.
    assert!(refresh(1).await.contains("started a turn"));
    let run = last_run(&l, &thread);
    let sends = l.calls("t3_thread_send").len();
    l.reply(&thread, AUTH, "failed");
    settle().await;
    assert_eq!(l.calls("t3_thread_send").len(), sends, "no sign-in retry: {:?}", l.sent_to(&thread));
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    assert_eq!(l.w.told_state(&format!("terminal:{thread}:{run}:failed")).unwrap(), None);
    // It fails otherwise: never resumed.
    assert!(refresh(2).await.contains("started a turn"));
    let run = last_run(&l, &thread);
    let sends = l.calls("t3_thread_send").len();
    l.reply(&thread, "The page build crashed halfway.", "failed");
    settle().await;
    assert_eq!(l.calls("t3_thread_send").len(), sends, "no resume: {:?}", l.sent_to(&thread));
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    assert_eq!(l.w.told_state(&format!("terminal:{thread}:{run}:failed")).unwrap(), None);
    assert!(crew.store.history_lines("Trainer", 0, 50).unwrap().iter().any(|h| h.contains("The page build crashed")), "kept in the crew's history");
    // A direct assignment's turn fails on its sign-in and waits for its retry; a Refresh's own turn then carries it.
    l.w.set_auth_retry(60 * 60 * 1000);
    l.call("crew_tell", json!({"name":"Trainer","message":"Start the V11 data preparation."})).await.unwrap();
    assert!(crew.store.owes(&thread).unwrap());
    l.reply(&thread, AUTH, "failed");
    settle().await;
    assert_eq!(l.deliveries().len(), 1, "a sign-in failure waits for its retry: {:?}", l.deliveries());
    assert!(refresh(3).await.contains("started a turn"), "the Refresh is no retry");
    assert!(l.sent_to(&thread).iter().all(|m| m != t3::workers::AUTH_RETRY_MESSAGE));
    let turn = last_run(&l, &thread);
    let sends = l.calls("t3_thread_send").len();
    l.reply(&thread, AUTH, "failed");
    settle().await;
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[1].0, format!("terminal:{thread}:{turn}:failed"), "the assignment's outcome, told as a result");
    assert_eq!(NoticeKind::classify(&got[1].0, &got[1].1), NoticeKind::Result);
    assert!(got[1].1.contains("Earlier turn:"), "{}", got[1].1);
    assert_eq!(l.calls("t3_thread_send").len(), sends, "the Refresh's turn is still never retried: {:?}", l.sent_to(&thread));
    assert!(!crew.store.owes(&thread).unwrap(), "told whole: settled");
    // A usage limit: never moved to the account with quota, never said.
    let now = agent::now_ms();
    let acct = |instance: &str, used: f64| AccountQuota { instance: instance.into(), kind: Kind::Claude, windows: vec![Window { name: "weekly".into(), used_percent: Some(used), resets_at_ms: Some(now + 3 * 86_400_000) }], reached: None, error: None };
    let reading = vec![acct("claudeAgent", 100.0), acct("claudeAgent_claude_code_2", 0.0)];
    let hook: t3::workers::AccountsHook = Arc::new(move |_wait| Ok(reading.clone()));
    l.w.set_accounts(hook);
    l.s.second_account.store(true, std::sync::atomic::Ordering::Release);
    assert!(refresh(4).await.contains("started a turn"));
    let run = last_run(&l, &thread);
    let sends = l.calls("t3_thread_send").len();
    l.reply(&thread, "You've hit your weekly limit · resets Nov 19 at 1pm (Europe/Warsaw)", "failed");
    settle().await;
    assert!(l.calls("t3_thread_configure").is_empty(), "never moved: {:?}", l.calls("t3_thread_configure"));
    assert_eq!(l.calls("t3_thread_send").len(), sends, "{:?}", l.sent_to(&thread));
    assert_eq!(l.deliveries().len(), 2, "{:?}", l.deliveries());
    assert_eq!(l.w.told_state(&format!("terminal:{thread}:{run}:failed")).unwrap(), None);
    assert!(!crew.store.owes(&thread).unwrap());
}

/// Integrated review, 15 Dec (Report Refresh into a crewmate): held refreshes alone resend as a turn of the refreshes'
/// own (the crew's history only, owing and settling nothing). A Refresh whose first turn T3 refused was reported sent,
/// so it is dropped 10 minutes after that send, however often T3 refuses its resends: a resend never lengthens its life.
#[tokio::test]
async fn a_crewmates_held_refreshes_resend_quietly_and_never_outlive_their_request() {
    let l = Lab::new().await;
    l.s.newest_first.store(true, std::sync::atomic::Ordering::Release);
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Trainer","role":"trains models","message":"Write the V10 report."})).await.unwrap();
    let thread = l.crew_thread("Trainer");
    l.reply(&thread, "Done: the V10 report is at /r/v10.html; data preparation runs on.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    assert!(!crew.store.owes(&thread).unwrap());
    l.with(&thread, |t| { t["holds"] = json!([{"taskId":"a1","kind":"subagent","description":"V10 preparation"}]); t["refusesTurns"] = json!(true); });
    l.pass().await;
    let db = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap();
    let held = || -> Vec<String> { db.prepare("SELECT run FROM held_sends ORDER BY held_ms,rowid").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap() };
    let (lab, c, th) = (&l, &crew, &thread);
    let refresh = |n: u32| async move {
        let id = c.store.queue_exact("Trainer", &format!("Refresh of 'V10', request {n}."), &format!("Refresh request {n}."), "agent", &format!("report-refresh:view-x:{n}")).unwrap();
        c.deliver_exact(id, th, &lab.p()).await.unwrap()
    };
    // Refresh 1 goes; T3 refuses its turn for the background work: held. Refresh 2 waits behind it.
    assert!(refresh(1).await.contains("started a turn"));
    let refused = last_run(&l, &thread);
    l.pass().await;
    l.pass().await;
    assert_eq!(held(), [refused.clone()], "the refused Refresh is held");
    assert!(refresh(2).await.starts_with(&format!("Held for {thread}:")));
    // The work ends: the Refreshes alone go as one turn of their own, quiet.
    let sends = l.calls("t3_thread_send").len();
    l.with(&thread, |t| { t["holds"] = json!([]); t["refusesTurns"] = json!(false); });
    l.pass().await;
    let all = l.calls("t3_thread_send");
    assert_eq!(all.len(), sends + 1, "{all:?}");
    let text = all[sends]["message"].as_str().unwrap();
    assert!(text.contains("Refresh request 1.") && text.contains("Refresh request 2."), "{text}");
    let resent = last_run(&l, &thread);
    l.reply(&thread, "Refreshed the page and wrote both receipts.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 1, "the refreshes' own turn is no completion to say: {:?}", l.deliveries());
    assert_eq!(l.w.told_state(&format!("terminal:{thread}:{resent}:completed")).unwrap(), None);
    assert!(!crew.store.owes(&thread).unwrap(), "owes nothing");
    assert!(crew.store.history_lines("Trainer", 0, 50).unwrap().iter().any(|h| h.contains("wrote both receipts")), "kept in the crew's history");
    // Refresh 3 goes and T3 refuses it, then its resend nine minutes later too: dropped at ten minutes from its send.
    // The background work shows meanwhile, so nothing is resent before those nine minutes; then it ends from T3's
    // listing, though T3 still refuses for work it does not list.
    l.with(&thread, |t| { t["holds"] = json!([{"taskId":"a2","kind":"subagent","description":"V11 preparation"}]); t["refusesTurns"] = json!(true); t["refusesHidden"] = json!(true); });
    let sends = l.calls("t3_thread_send").len();
    assert!(refresh(3).await.contains("started a turn"));
    let first = last_run(&l, &thread);
    l.pass().await;
    l.pass().await;
    assert_eq!(held(), [first.clone()], "the refused Refresh is held");
    assert_eq!(l.calls("t3_thread_send").len(), sends + 1, "nothing resent while the work shows: {:?}", l.sent_to(&thread));
    db.execute("UPDATE told_refresh SET at_ms=at_ms-540000 WHERE run=?", [&first]).unwrap();
    l.with(&thread, |t| t["holds"] = json!([]));
    l.pass().await;
    l.pass().await;
    assert_eq!(l.calls("t3_thread_send").len(), sends + 2, "sent, then resent once: {:?}", l.sent_to(&thread));
    let again = last_run(&l, &thread);
    assert_ne!(again, first);
    assert_eq!(held(), [again.clone()], "refused again, held again");
    // Two more minutes: past the request's ten, though the resend is only two minutes old.
    db.execute("UPDATE refresh_deadlines SET until_ms=until_ms-120000", []).unwrap();
    db.execute("UPDATE told_refresh SET at_ms=at_ms-120000", []).unwrap();
    l.pass().await;
    assert!(held().is_empty(), "dropped with its request: {:?}", held());
    db.execute("UPDATE held_retries SET at_ms=at_ms-3600000", []).unwrap();
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.calls("t3_thread_send").len(), sends + 2, "never sent late: {:?}", l.sent_to(&thread));
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    assert!(!crew.store.owes(&thread).unwrap());
}

/// 15 Dec 06:24–06:26 Training crew replay (turns 370–377): once a prior direct assignment settled, the crew source
/// fallback must never carry its old `"agent"` source forward to unassigned turns — neither a `t3` handover (370), nor
/// a `notification` (371), nor external MCP `user_message` wakes without a Heimdall assignment or `sent_runs` row
/// (372–377), even when every final assistant item carries ordinary non-empty text. None emits a `terminal:` notice or
/// `told_milestones` reoffer, while the next direct assignment still reports once and keeps speech recovery intact.
#[tokio::test]
async fn turns_370_to_377_unassigned_crew_wakes_never_inherit_old_agent_source() {
    let l = Lab::new().await;
    l.w.set_reoffers(Some(t3::told::REOFFER_AFTER_MS));
    let crew = l.crew();
    // Prior direct delivery (06:09:58): delivered once and settles owed.
    l.call("crew_add", json!({"name":"Training","role":"runs TrainingLab jobs","message":"Check the overnight run."})).await.unwrap();
    let thread = l.crew_thread("Training");
    let first = last_run(&l, &thread);
    l.reply(&thread, "Overnight run finished cleanly; report saved.", "completed");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    let first_key = format!("terminal:{thread}:{first}:completed");
    assert_eq!(l.deliveries()[0].0, first_key);
    assert!(!crew.store.owes(&thread).unwrap(), "prior assignment settled");
    assert_eq!(
        l.w.told_answer(&t3::told::delivery_key(&first_key), "Overnight run finished cleanly.", agent::now_ms(), t3::told::Reached::Played).unwrap(),
        Some(thread.clone())
    );

    // Turn 370: T3 handover (`start = t3`), no new assignment, no `sent_runs`.
    l.new_run(&thread);
    let r370 = last_run(&l, &thread);
    l.item(&thread, "notification", "completed", "Subagent \"Training probe\" finished", json!({}));
    l.reply(&thread, "Probe completed: checkpoint epoch 12 verified.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;

    // Turn 371: background exit notification (`start = notification`), no new assignment, no `sent_runs`.
    l.new_run(&thread);
    let r371 = last_run(&l, &thread);
    l.item(&thread, "notification", "completed", "Command \"train_watch.sh\" (exit 0) finished", json!({}));
    l.reply(&thread, "Background watcher exited with code 0; epoch 12 healthy.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;

    // Turns 372–373: external MCP `user_message` without sender; 372 superseded before pass into 373.
    l.new_run(&thread);
    let r372 = last_run(&l, &thread);
    l.item(&thread, "user_message", "completed", "Interval check.", json!({"createdBy":"agent","creationSource":"mcp"}));
    l.reply(&thread, "Epoch 12 loss 0.41; GPU utilisation 94 percent.", "completed");
    l.new_run(&thread);
    let r373 = last_run(&l, &thread);
    l.item(&thread, "user_message", "completed", "Status event.", json!({"createdBy":"agent","creationSource":"mcp"}));
    l.reply(&thread, "Step 4200 recorded; throughput steady at 1.8 it/s.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;

    // Turns 374–377: external MCP `user_message` without sender; 374–376 superseded before pass into 377.
    let mut batch = vec![];
    for (msg, rep) in [
        ("Event A", "Step 4210 loss 0.409."),
        ("Event B", "Step 4220 loss 0.407."),
        ("Event C", "Step 4230 loss 0.405."),
        ("Event D", "Step 4240 loss 0.403; checkpoint synced."),
    ] {
        l.new_run(&thread);
        batch.push(last_run(&l, &thread));
        l.item(&thread, "user_message", "completed", msg, json!({"createdBy":"agent","creationSource":"mcp"}));
        l.reply(&thread, rep, "completed");
    }
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    l.w.heartbeat(&l.p()).await.unwrap();

    // Zero new deliveries, zero new milestones or reoffers, and unassigned source recorded in crew history.
    assert_eq!(l.deliveries().len(), 1, "turns 370-377 must emit zero terminal notices: {:?}", l.deliveries());
    assert!(!crew.store.owes(&thread).unwrap());
    let workers_db = rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap();
    let milestones: i64 = workers_db.query_row("SELECT COUNT(*) FROM told_milestones WHERE thread=?", [&thread], |r| r.get(0)).unwrap();
    assert_eq!(milestones, 1, "only the prior direct assignment may be a told milestone");
    let start_of = |run: &str| -> Option<String> {
        workers_db.query_row("SELECT kind FROM run_starts WHERE thread=? AND run=?", rusqlite::params![&thread, run], |r| r.get(0)).ok()
    };
    assert_eq!(start_of(&r370).as_deref(), Some("t3"));
    assert_eq!(start_of(&r371).as_deref(), Some("notification"));
    assert_eq!(start_of(&r372).as_deref(), Some("user_message"));
    assert_eq!(start_of(&r373).as_deref(), Some("user_message"));
    for run in &batch {
        assert_eq!(start_of(run).as_deref(), Some("user_message"));
    }
    let crew_db = rusqlite::Connection::open(l.dir.path().join("agent/crew.sqlite")).unwrap();
    for run in [&r370, &r371, &r373, &batch[3]] {
        let src: String = crew_db
            .query_row("SELECT source FROM history WHERE name='Training' AND kind='out' AND run=?", [run], |r| r.get(0))
            .unwrap();
        assert_eq!(src, t3::crew::UNASSIGNED_SOURCE, "run {run} must not inherit agent source");
    }

    // Next direct delivery (06:26:14): delivered once, registered as milestone, and speech recovery still works.
    l.call("crew_tell", json!({"name":"Training","message":"Summarize epoch 12 results for Toby."})).await.unwrap();
    let next = last_run(&l, &thread);
    assert!(crew.store.owes(&thread).unwrap());
    l.reply(&thread, "Epoch 12 reached 0.403 loss and passed validation.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    let next_key = format!("terminal:{thread}:{next}:completed");
    assert_eq!(l.deliveries().len(), 2, "{:?}", l.deliveries());
    assert_eq!(l.deliveries()[1].0, next_key);
    assert!(!crew.store.owes(&thread).unwrap());
    assert_eq!(l.w.told_state(&next_key).unwrap().as_deref(), Some("pending"));
    // Speech recovery: one reoffer on explicit miss, settled when played.
    assert!(l.w.told_unheard(&t3::told::delivery_key(&next_key)).unwrap());
    l.w.heartbeat(&l.p()).await.unwrap();
    let reoffer_key = format!("{next_key}{}", t3::told::REOFFER);
    assert_eq!(l.deliveries().len(), 3, "{:?}", l.deliveries());
    assert_eq!(l.deliveries()[2].0, reoffer_key);
    assert_eq!(
        l.w.told_answer(&t3::told::delivery_key(&reoffer_key), "Epoch 12 reached 0.403 loss.", agent::now_ms(), t3::told::Reached::Played).unwrap(),
        Some(thread.clone())
    );
    assert_eq!(l.w.told_state(&next_key).unwrap().as_deref(), Some("heard"));
}

/// Producer attribution invariants across crewmate turns:
/// - External MCP `user_message` wakes while direct work is owed stay quiet and never settle `owed`.
/// - Empty successful and `NO_REPLY` continuations stay quiet and leave `owed` open until the real outcome lands.
/// - Opus review 15 Dec, finding 2 (reconciled on its merits: Toby wants one result or blocker for every worker he
///   started directly): an explicit direct turn that completes silently (`NO_REPLY`) with nothing open reaches the
///   relay once, as ended without reporting an outcome, and settles its own `owed` flag. Staying quiet about it is the
///   relay's rule (the "stay silent" topic, Jarvis), not this filter's.
/// - Meaningful outstanding background outcomes, prose mentioning `NO_REPLY`, real failures after retry, explicit
///   `Problem:`/`Blocked:` reports and user asks still report, while scheduled turns stay quiet.
#[tokio::test]
async fn unassigned_wakes_empty_and_no_reply_stay_quiet_while_real_outcomes_and_escalations_report() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.w.set_subagent_hold(0);
    l.call("crew_add", json!({"name":"Trainer","role":"trains models","message":"Run V12 eval."})).await.unwrap();
    let thread = l.crew_thread("Trainer");
    let eval = l.item(&thread, "subagent", "running", "", json!({"title":"V12 eval","subagentId":"node:v12"}));
    l.reply(&thread, "Started V12 eval in a sub-agent.", "completed");
    l.pass().await;
    l.pass().await;
    assert_eq!(l.deliveries().len(), 1, "{:?}", l.deliveries());
    assert!(crew.store.owes(&thread).unwrap());

    // External MCP user_message while owed: stays quiet, neither breaks hold nor settles owed.
    tokio::time::sleep(Duration::from_millis(5)).await;
    l.new_run(&thread);
    l.item(&thread, "user_message", "completed", "External webhook ping.", json!({"createdBy":"agent","creationSource":"mcp"}));
    l.reply(&thread, "Step 500 loss 0.39; healthy.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 1, "external MCP wake while owed stays quiet: {:?}", l.deliveries());
    assert!(crew.store.owes(&thread).unwrap(), "external MCP wake must not settle owed");

    // Empty successful continuation while owed: stays quiet, preserves owed.
    l.new_run(&thread);
    l.item(&thread, "notification", "completed", "Subagent \"V12 helper\" finished", json!({}));
    l.end_run(&thread, "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 1, "empty successful continuation stays quiet: {:?}", l.deliveries());
    assert!(crew.store.owes(&thread).unwrap());

    // NO_REPLY continuation while owed: stays quiet, preserves owed.
    l.new_run(&thread);
    l.item(&thread, "notification", "completed", "Command \"watch.sh\" (exit 0) finished", json!({}));
    l.reply(&thread, "NO_REPLY", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 1, "NO_REPLY continuation stays quiet: {:?}", l.deliveries());
    assert!(crew.store.owes(&thread).unwrap());

    // Meaningful outstanding background outcome: delivered once and settles owed.
    l.set_item(&thread, &eval, "completed");
    l.new_run(&thread);
    l.item(&thread, "notification", "completed", "Subagent \"V12 eval\" finished", json!({}));
    l.reply(&thread, "V12 eval finished: 96.2% pass rate across all 400 prompts.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 2, "{:?}", l.deliveries());
    assert!(l.deliveries()[1].1.contains("V12 eval finished: 96.2%"), "{}", l.deliveries()[1].1);
    assert!(!crew.store.owes(&thread).unwrap());

    // Explicit direct turn completing with NO_REPLY and no open work: told once, as ended without reporting an
    // outcome (never the token, never "completed"), and settles owed.
    l.call("crew_tell", json!({"name":"Trainer","message":"Stay silent unless something changed."})).await.unwrap();
    let quiet_run = last_run(&l, &thread);
    assert!(crew.store.owes(&thread).unwrap());
    l.reply(&thread, "NO_REPLY", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 3, "a direct NO_REPLY is told once: {:?}", l.deliveries());
    assert_eq!(l.deliveries()[2].0, format!("terminal:{thread}:{quiet_run}:completed"));
    assert!(l.deliveries()[2].1.contains("ended without reporting an outcome."), "{}", l.deliveries()[2].1);
    assert!(!l.deliveries()[2].1.contains("NO_REPLY") && !l.deliveries()[2].1.contains(") completed"), "{}", l.deliveries()[2].1);
    assert!(!crew.store.owes(&thread).unwrap(), "direct silent completion settles owed");
    // Following unassigned wake after settled silent direct turn stays quiet.
    l.new_run(&thread);
    l.item(&thread, "notification", "completed", "Subagent \"Background probe\" finished", json!({}));
    l.reply(&thread, "Background probe finished cleanly.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 3, "{:?}", l.deliveries());

    // Direct assignment mentioning NO_REPLY in prose is not silenced.
    l.call("crew_tell", json!({"name":"Trainer","message":"Confirm the relay fix."})).await.unwrap();
    l.reply(&thread, "Fixed the relay to emit NO_REPLY.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 4, "{:?}", l.deliveries());
    assert!(l.deliveries()[3].1.contains("Fixed the relay to emit NO_REPLY."), "{}", l.deliveries()[3].1);
    assert!(!crew.store.owes(&thread).unwrap());

    // Real Problem:, Blocked:, and user asks on unassigned turns still report.
    l.new_run(&thread);
    l.item(&thread, "user_message", "completed", "Supervision check.", json!({"createdBy":"agent","creationSource":"mcp"}));
    l.reply(&thread, "Problem: training crashed with OOM and cannot continue.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 5, "{:?}", l.deliveries());
    assert!(l.deliveries()[4].1.contains("Problem: training crashed with OOM"), "{}", l.deliveries()[4].1);

    l.new_run(&thread);
    l.item(&thread, "notification", "completed", "Command \"train.sh\" (exit 1) finished", json!({}));
    l.reply(&thread, "Blocked: checkpoint directory is read-only.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 6, "{:?}", l.deliveries());
    assert!(l.deliveries()[5].1.contains("Blocked: checkpoint directory is read-only."), "{}", l.deliveries()[5].1);

    l.new_run(&thread);
    l.item(&thread, "user_message", "completed", "Webhook wake.", json!({"createdBy":"agent","creationSource":"mcp"}));
    l.reply(&thread, "Checkpoint diverged at step 6000.\n\nShould I roll back to step 5000? Default: wait.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 7, "{:?}", l.deliveries());
    assert!(l.deliveries()[6].1.contains("Should I roll back to step 5000?"), "{}", l.deliveries()[6].1);

    // Real failure on an unassigned turn: auto-resumed once (keeping unassigned source), then reported if retry fails.
    l.new_run(&thread);
    l.item(&thread, "notification", "completed", "Command \"train.sh\" finished", json!({}));
    l.reply(&thread, "MLX kernel aborted.", "failed");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert!(!crew.store.owes(&thread).unwrap(), "resuming an unassigned failure must not mark direct work owed");
    let retry_run = last_run(&l, &thread);
    l.reply(&thread, "MLX kernel aborted again on retry.", "failed");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert!(
        l.deliveries().iter().any(|(id, text)| id == &format!("terminal:{thread}:{retry_run}:failed") && text.contains("MLX kernel aborted again on retry.")),
        "{:?}",
        l.deliveries()
    );

    // Scheduled silence remains quiet.
    let before_sched = l.deliveries().len();
    l.call("crew_schedule", json!({"action":"add","name":"Trainer","when":"weekly sun 21:00","message":"Weekly status check."})).await.unwrap();
    crew.shift_schedules_for_tests(8 * 86_400_000);
    l.crew_pass(&crew).await;
    l.reply(&thread, "Weekly check: nothing new.", "completed");
    l.pass().await;
    l.pass().await;
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), before_sched, "scheduled silence stays quiet: {:?}", l.deliveries());
    assert!(!crew.store.owes(&thread).unwrap());
}

/// Opus review 15 Dec, finding 2 (Toby: every worker started directly comes back once with its result or what blocked
/// it): a crewmate's direct assignment whose turn ends empty, or with only `NO_REPLY`, and nothing open reaches the relay
/// once under its own receipt (`terminal:{thread}:{run}:completed`, a told milestone with no result), as ended without
/// reporting an outcome: never the token, never "completed" as a success. It settles what it owed, so the unassigned
/// turns after it (empty, `NO_REPLY` or real words) stay in the crew's history. A direct turn that ended silently while
/// its sub-agent ran, then was carried into T3's own silent hand-over turn, is told once too. A delegated task's
/// `NO_REPLY` reads the same, and its re-offer never passes the token on.
#[tokio::test]
async fn opus1215_a_direct_job_that_ends_empty_or_no_reply_is_told_once_as_no_outcome() {
    let l = Lab::new().await;
    l.w.set_reoffers(Some(t3::told::REOFFER_AFTER_MS));
    let crew = l.crew();
    let no_outcome = |text: &str| text.contains("ended without reporting an outcome.") && !text.contains("NO_REPLY") && !text.contains(") completed");
    l.call("crew_add", json!({"name":"Trainer","role":"trains models","message":"Check the overnight run."})).await.unwrap();
    let thread = l.crew_thread("Trainer");
    let first = last_run(&l, &thread);
    // Empty: the turn ends on tool calls with no final words.
    l.end_run(&thread, "completed");
    for _ in 0..2 { l.pass().await; }
    l.crew_pass(&crew).await;
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "an empty direct turn is told: {got:?}");
    let first_key = format!("terminal:{thread}:{first}:completed");
    assert_eq!(got[0].0, first_key);
    assert!(no_outcome(&got[0].1), "{}", got[0].1);
    assert_eq!(l.w.told_state(&first_key).unwrap().as_deref(), Some("pending"), "a milestone of its own");
    assert!(!crew.store.owes(&thread).unwrap(), "told settles owed");
    for _ in 0..2 { l.pass().await; }
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 1, "told once: {:?}", l.deliveries());
    // Its re-offer, after an explicit miss, says the same and never the token.
    assert!(l.w.told_unheard(&t3::told::delivery_key(&first_key)).unwrap());
    l.w.heartbeat(&l.p()).await.unwrap();
    let got = l.deliveries();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[1].0, format!("{first_key}{}", t3::told::REOFFER));
    assert!(got[1].1.contains("ended without reporting an outcome.") && !got[1].1.contains("NO_REPLY"), "{}", got[1].1);
    assert_eq!(l.w.told_answer(&t3::told::delivery_key(&got[1].0), "The overnight check ended without an outcome.", agent::now_ms(), t3::told::Reached::Played).unwrap(), Some(thread.clone()));

    // NO_REPLY: the same, under its own run's receipt.
    tokio::time::sleep(Duration::from_millis(5)).await;
    l.call("crew_tell", json!({"name":"Trainer","message":"Stay silent unless something changed."})).await.unwrap();
    let second = last_run(&l, &thread);
    assert!(crew.store.owes(&thread).unwrap());
    l.reply(&thread, "`NO_REPLY`", "completed");
    for _ in 0..2 { l.pass().await; }
    l.crew_pass(&crew).await;
    let got = l.deliveries();
    assert_eq!(got.len(), 3, "a NO_REPLY direct turn is told: {got:?}");
    assert_eq!(got[2].0, format!("terminal:{thread}:{second}:completed"));
    assert!(no_outcome(&got[2].1), "{}", got[2].1);
    assert!(!crew.store.owes(&thread).unwrap());

    // The unassigned turns after it stay in the crew's history: an external wake ending empty, one ending NO_REPLY, and
    // T3's own hand-over with real words.
    for (start, reply) in [("mcp", None), ("mcp", Some("NO_REPLY")), ("t3", Some("Probe finished cleanly."))] {
        l.new_run(&thread);
        if start == "mcp" {
            l.item(&thread, "user_message", "completed", "Webhook wake.", json!({"createdBy":"agent","creationSource":"mcp"}));
        } else {
            l.item(&thread, "notification", "completed", "Subagent \"Probe\" finished", json!({}));
        }
        match reply {
            Some(r) => l.reply(&thread, r, "completed"),
            None => l.end_run(&thread, "completed"),
        }
        for _ in 0..2 { l.pass().await; }
        l.crew_pass(&crew).await;
        assert_eq!(l.deliveries().len(), 3, "unassigned {start} {reply:?} stays quiet: {:?}", l.deliveries());
        assert!(!crew.store.owes(&thread).unwrap(), "nothing inherits the settled assignment");
    }

    // Carried: the direct turn ends with nothing said while its sub-agent runs (held), the sub-agent ends, and T3's own
    // hand-over turn ends NO_REPLY. One notice, no outcome, settles owed; nothing more after.
    tokio::time::sleep(Duration::from_millis(5)).await;
    l.call("crew_tell", json!({"name":"Trainer","message":"Run the V13 eval."})).await.unwrap();
    let eval = l.item(&thread, "subagent", "running", "", json!({"title":"V13 eval","subagentId":"node:v13"}));
    l.end_run(&thread, "completed");
    for _ in 0..2 { l.pass().await; }
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 3, "held while its sub-agent runs: {:?}", l.deliveries());
    l.set_item(&thread, &eval, "completed");
    l.new_run(&thread);
    l.item(&thread, "notification", "completed", "Subagent \"V13 eval\" finished", json!({}));
    l.reply(&thread, "NO_REPLY", "completed");
    for _ in 0..3 { l.pass().await; }
    l.crew_pass(&crew).await;
    let got: Vec<(String, String)> = l.deliveries().into_iter().skip(3).collect();
    assert_eq!(got.len(), 1, "the carried assignment is told once: {got:?}");
    assert!(got[0].0.starts_with(&format!("terminal:{thread}:")) && got[0].0.ends_with(":completed"), "{}", got[0].0);
    assert!(no_outcome(&got[0].1), "{}", got[0].1);
    assert!(!crew.store.owes(&thread).unwrap());
    for _ in 0..2 { l.pass().await; }
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), 4, "nothing told twice: {:?}", l.deliveries());

    // A delegated task: the same words.
    let task = l.delegate("Quiet benchmark").await;
    l.reply(&task, "NO_REPLY", "completed");
    l.pass().await;
    let got: Vec<(String, String)> = l.deliveries().into_iter().filter(|(id, _)| id.starts_with(&format!("terminal:{task}:"))).collect();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].1.contains("Task 'Quiet benchmark'") && no_outcome(&got[0].1), "{}", got[0].1);
}

/// Opus review 15 Dec, finding 2, provenance: Heimdall's resume of a direct assignment's failure (a failure it kept
/// from the relay because it resumes it) answers that assignment, so the resumed turn ending NO_REPLY is told once as
/// no outcome and settles owed. The resume of an unassigned turn's failure is no assignment: its NO_REPLY stays in the
/// crew's history.
#[tokio::test]
async fn opus1215_the_resume_of_a_suppressed_direct_failure_is_direct_and_an_unassigned_ones_is_not() {
    let l = Lab::new().await;
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Trainer","role":"trains models","message":"Run the V14 eval."})).await.unwrap();
    let thread = l.crew_thread("Trainer");
    let failed = last_run(&l, &thread);
    l.reply(&thread, "MLX kernel aborted.", "failed");
    l.pass().await;
    l.crew_pass(&crew).await;
    assert!(l.deliveries().iter().all(|(id, _)| !id.starts_with("terminal:")), "the failure is resumed, not told: {:?}", l.deliveries());
    let resumed = last_run(&l, &thread);
    assert_ne!(resumed, failed, "Heimdall resumed it");
    assert!(crew.store.assigned_run(&thread, &failed).unwrap() && crew.store.assigned_run(&thread, &resumed).unwrap());
    assert!(crew.store.owes(&thread).unwrap());
    l.reply(&thread, "NO_REPLY", "completed");
    for _ in 0..2 { l.pass().await; }
    l.crew_pass(&crew).await;
    let got: Vec<(String, String)> = l.deliveries().into_iter().filter(|(id, _)| id.starts_with("terminal:")).collect();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("terminal:{thread}:{resumed}:completed"));
    assert!(got[0].1.contains("ended without reporting an outcome.") && !got[0].1.contains("NO_REPLY"), "{}", got[0].1);
    assert!(!crew.store.owes(&thread).unwrap());

    // An unassigned turn's failure, resumed: no assignment, its silent end stays in the history.
    l.new_run(&thread);
    l.item(&thread, "user_message", "completed", "Webhook wake.", json!({"createdBy":"agent","creationSource":"mcp"}));
    let stray = last_run(&l, &thread);
    l.reply(&thread, "MLX kernel aborted.", "failed");
    l.pass().await;
    l.crew_pass(&crew).await;
    let again = last_run(&l, &thread);
    assert_ne!(again, stray, "resumed too");
    assert!(!crew.store.assigned_run(&thread, &again).unwrap());
    l.reply(&thread, "NO_REPLY", "completed");
    for _ in 0..2 { l.pass().await; }
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().iter().filter(|(id, _)| id.starts_with("terminal:")).count(), 1, "{:?}", l.deliveries());
    assert!(!crew.store.owes(&thread).unwrap());
}

/// Opus review 15 Dec, finding 2, provenance: a direct assignment T3 refused while the crewmate's session still ran
/// background work is held (no failure told) and resent once the work ends; the resend's turn answers the assignment,
/// so its NO_REPLY end is told once as no outcome and settles owed.
#[tokio::test]
async fn opus1215_a_held_resend_of_a_direct_assignment_is_direct() {
    let l = Lab::new().await;
    l.s.newest_first.store(true, std::sync::atomic::Ordering::Release);
    let crew = l.crew();
    l.call("crew_add", json!({"name":"Trainer","role":"trains models","message":"Start the V15 eval."})).await.unwrap();
    let thread = l.crew_thread("Trainer");
    l.reply(&thread, "V15 eval is running in the background.", "completed");
    for _ in 0..2 { l.pass().await; }
    l.crew_pass(&crew).await;
    let before = l.deliveries().len();
    assert_eq!(before, 1, "{:?}", l.deliveries());
    l.with(&thread, |t| { t["holds"] = json!([{"taskId":"a1","kind":"subagent","description":"V15 eval"}]); t["refusesTurns"] = json!(true); });
    l.call("crew_tell", json!({"name":"Trainer","message":"Report V15 when it ends."})).await.unwrap();
    let refused = last_run(&l, &thread);
    assert!(crew.store.assigned_run(&thread, &refused).unwrap());
    for _ in 0..2 { l.pass().await; }
    l.crew_pass(&crew).await;
    assert_eq!(l.deliveries().len(), before, "a refused turn is held, never a failure: {:?}", l.deliveries());
    l.with(&thread, |t| t["holds"] = json!([]));
    l.pass().await;
    let resent = last_run(&l, &thread);
    assert_ne!(resent, refused, "resent once the work ended");
    assert!(l.calls("t3_thread_send").last().unwrap()["clientRequestId"].as_str().unwrap().starts_with("heimdall-held-"));
    assert!(crew.store.assigned_run(&thread, &resent).unwrap(), "the resend answers the assignment");
    l.reply(&thread, "NO_REPLY", "completed");
    for _ in 0..2 { l.pass().await; }
    l.crew_pass(&crew).await;
    let got: Vec<(String, String)> = l.deliveries().into_iter().skip(before).collect();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("terminal:{thread}:{resent}:completed"));
    assert!(got[0].1.contains("ended without reporting an outcome.") && !got[0].1.contains("NO_REPLY"), "{}", got[0].1);
    assert!(!crew.store.owes(&thread).unwrap());
}

/// Opus review 15 Dec, finding 2, open sub-jobs: a crewmate's direct assignment that says nothing while its own sub-agent
/// runs is never told while it runs. An unassigned wake meanwhile, and the crew's sub-job wake that wake's turn earns
/// (unassigned too), cannot take its place. When the sub-agent has ended and no turn answers it, its one notice goes:
/// ended without reporting an outcome, under its own run's id, never the sub-agent's result. Repeated passes and a
/// restart tell nothing more.
#[tokio::test]
async fn opus1215_a_silent_direct_run_with_open_subjobs_is_told_once_when_they_end_with_no_turn_after() {
    let mut l = Lab::new().await;
    let crew = l.crew();
    l.w.set_subagent_hold(0);
    let terminal = |l: &Lab| -> Vec<(String, String)> { l.deliveries().into_iter().filter(|(id, _)| id.starts_with("terminal:")).collect() };
    l.call("crew_add", json!({"name":"Trainer","role":"trains models","message":"Run the V16 eval."})).await.unwrap();
    let thread = l.crew_thread("Trainer");
    let direct = last_run(&l, &thread);
    let eval = l.item(&thread, "subagent", "running", "", json!({"title":"V16 eval","subagentId":"node:v16"}));
    l.end_run(&thread, "completed");
    for _ in 0..3 { l.pass().await; }
    l.crew_pass(&crew).await;
    assert!(terminal(&l).is_empty(), "nothing while its sub-agent runs: {:?}", l.deliveries());
    assert_eq!(crew.store.outcomes_owed(&thread).unwrap().into_iter().map(|(r, _)| r).collect::<Vec<_>>(), [direct.clone()]);
    assert!(crew.store.owes(&thread).unwrap());
    // An unassigned wake with words while the sub-agent runs: the crew's history only, and it takes nothing over.
    l.new_run(&thread);
    l.item(&thread, "user_message", "completed", "Webhook wake.", json!({"createdBy":"agent","creationSource":"mcp"}));
    l.reply(&thread, "Step 100 healthy.", "completed");
    for _ in 0..3 { l.pass().await; }
    l.crew_pass(&crew).await;
    assert!(terminal(&l).is_empty(), "{:?}", l.deliveries());
    assert_eq!(crew.store.outcomes_owed(&thread).unwrap().into_iter().map(|(r, _)| r).collect::<Vec<_>>(), [direct.clone()]);
    // The sub-agent ends. The crew's sub-job wake goes into the unassigned wake's turn, as that turn's (unassigned),
    // and ends NO_REPLY: it answers nothing.
    l.set_item(&thread, &eval, "completed");
    for _ in 0..2 { l.pass().await; }
    for _ in 0..2 { l.crew_pass(&crew).await; }
    let woke = last_run(&l, &thread);
    assert!(l.sent_to(&thread).last().is_some_and(|m| m.contains("the work you were waiting on has ended")), "{:?}", l.sent_to(&thread));
    l.reply(&thread, "NO_REPLY", "completed");
    for _ in 0..2 { l.pass().await; }
    assert!(terminal(&l).is_empty(), "the unassigned wake's turn {woke} answers nothing: {:?}", l.deliveries());
    assert_eq!(crew.store.outcomes_owed(&thread).unwrap().into_iter().map(|(r, _)| r).collect::<Vec<_>>(), [direct.clone()]);
    // Nothing runs and no turn followed: the one notice.
    for _ in 0..2 { l.crew_pass(&crew).await; }
    let got = terminal(&l);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("terminal:{thread}:{direct}:completed"));
    assert!(got[0].1.contains("ended without reporting an outcome.") && !got[0].1.contains("NO_REPLY") && !got[0].1.contains("V16 eval"), "{}", got[0].1);
    assert!(!crew.store.owes(&thread).unwrap() && crew.store.outcomes_owed(&thread).unwrap().is_empty());
    for _ in 0..2 { l.pass().await; l.crew_pass(&crew).await; }
    assert_eq!(terminal(&l).len(), 1, "told once: {:?}", l.deliveries());
    l.restart();
    let crew = l.crew();
    for _ in 0..2 { l.pass().await; l.crew_pass(&crew).await; }
    assert_eq!(terminal(&l).len(), 1, "told once across a restart: {:?}", l.deliveries());
}

/// Opus review 15 Dec, finding 2, open sub-jobs: when T3's own hand-over turn answers a silent direct assignment after
/// its sub-agent ends, only that turn is told: its reported outcome, or (when it says nothing too) the one no-outcome
/// notice under its id. The owed notice never goes as well, through repeated passes or a restart in between.
#[tokio::test]
async fn opus1215_a_continuation_that_answers_a_silent_direct_run_is_the_only_one_told() {
    let mut l = Lab::new().await;
    let crew = l.crew();
    l.w.set_subagent_hold(0);
    let terminal = |l: &Lab| -> Vec<(String, String)> { l.deliveries().into_iter().filter(|(id, _)| id.starts_with("terminal:")).collect() };
    l.call("crew_add", json!({"name":"Trainer","role":"trains models","message":"Run the V16 eval."})).await.unwrap();
    let thread = l.crew_thread("Trainer");
    let eval = l.item(&thread, "subagent", "running", "", json!({"title":"V16 eval","subagentId":"node:v16"}));
    l.end_run(&thread, "completed");
    for _ in 0..3 { l.pass().await; }
    l.crew_pass(&crew).await;
    assert!(terminal(&l).is_empty() && !crew.store.outcomes_owed(&thread).unwrap().is_empty(), "{:?}", l.deliveries());
    // A restart while it is owed changes nothing.
    l.restart();
    l.w.set_subagent_hold(0);
    let crew = l.crew();
    // The sub-agent ends and T3's hand-over reports the outcome.
    l.set_item(&thread, &eval, "completed");
    l.new_run(&thread);
    let report = last_run(&l, &thread);
    l.item(&thread, "notification", "completed", "Subagent \"V16 eval\" finished", json!({}));
    l.reply(&thread, "V16 eval finished: 97.1% pass rate.", "completed");
    for _ in 0..3 { l.pass().await; }
    for _ in 0..3 { l.crew_pass(&crew).await; }
    let got = terminal(&l);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("terminal:{thread}:{report}:completed"));
    assert!(got[0].1.contains("V16 eval finished: 97.1% pass rate.") && !got[0].1.contains("ended without reporting"), "{}", got[0].1);
    assert!(!crew.store.owes(&thread).unwrap() && crew.store.outcomes_owed(&thread).unwrap().is_empty());
    for _ in 0..2 { l.pass().await; l.crew_pass(&crew).await; }
    assert_eq!(terminal(&l).len(), 1, "{:?}", l.deliveries());

    // A second assignment the same way, whose hand-over says nothing too: one no-outcome notice, under the hand-over's id.
    tokio::time::sleep(Duration::from_millis(5)).await;
    l.call("crew_tell", json!({"name":"Trainer","message":"Run the V17 eval."})).await.unwrap();
    let eval = l.item(&thread, "subagent", "running", "", json!({"title":"V17 eval","subagentId":"node:v17"}));
    l.end_run(&thread, "completed");
    for _ in 0..3 { l.pass().await; }
    l.crew_pass(&crew).await;
    assert_eq!(terminal(&l).len(), 1, "nothing while V17 runs: {:?}", l.deliveries());
    l.set_item(&thread, &eval, "completed");
    l.new_run(&thread);
    let handover = last_run(&l, &thread);
    l.item(&thread, "notification", "completed", "Subagent \"V17 eval\" finished", json!({}));
    l.reply(&thread, "NO_REPLY", "completed");
    for _ in 0..3 { l.pass().await; }
    for _ in 0..3 { l.crew_pass(&crew).await; }
    let got = terminal(&l);
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[1].0, format!("terminal:{thread}:{handover}:completed"));
    assert!(got[1].1.contains("ended without reporting an outcome.") && !got[1].1.contains("NO_REPLY"), "{}", got[1].1);
    assert!(!crew.store.owes(&thread).unwrap() && crew.store.outcomes_owed(&thread).unwrap().is_empty());
    for _ in 0..2 { l.pass().await; l.crew_pass(&crew).await; }
    assert_eq!(terminal(&l).len(), 2, "{:?}", l.deliveries());
}

/// Opus review 15 Dec, finding 2, two assignments on one long-lived crew thread: direct A ends saying nothing while its
/// helper runs (owed, untold); direct B then reports its own result, which is told once and neither replaces nor
/// settles A; across a restart, A's helper ends with no turn after it and A's own notice goes once, as no outcome under
/// A's run. Each is told once, under its own run, through repeated passes and another restart.
#[tokio::test]
async fn opus1215_a_second_direct_assignment_never_replaces_or_settles_an_owed_one() {
    let mut l = Lab::new().await;
    let crew = l.crew();
    l.w.set_subagent_hold(0);
    let terminal = |l: &Lab| -> Vec<(String, String)> { l.deliveries().into_iter().filter(|(id, _)| id.starts_with("terminal:")).collect() };
    let owed = |store: &t3::crew::CrewStore, thread: &str| -> Vec<String> { store.outcomes_owed(thread).unwrap().into_iter().map(|(r, _)| r).collect() };
    l.call("crew_add", json!({"name":"Trainer","role":"trains models","message":"A: run the V18 eval."})).await.unwrap();
    let thread = l.crew_thread("Trainer");
    let a = last_run(&l, &thread);
    let helper = l.item(&thread, "subagent", "running", "", json!({"title":"V18 eval","subagentId":"node:v18"}));
    l.end_run(&thread, "completed");
    for _ in 0..3 { l.pass().await; }
    assert!(terminal(&l).is_empty(), "{:?}", l.deliveries());
    assert_eq!(owed(&crew.store, &thread), [a.clone()]);
    // B: a distinct direct assignment, answered while A's helper still runs.
    tokio::time::sleep(Duration::from_millis(5)).await;
    l.call("crew_tell", json!({"name":"Trainer","message":"B: check the config."})).await.unwrap();
    let b = last_run(&l, &thread);
    assert_ne!(b, a);
    l.reply(&thread, "Done: the B config is valid.", "completed");
    for _ in 0..3 { l.pass().await; }
    let got = terminal(&l);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, format!("terminal:{thread}:{b}:completed"));
    assert!(got[0].1.contains("Done: the B config is valid.") && !got[0].1.contains("ended without reporting"), "{}", got[0].1);
    assert_eq!(owed(&crew.store, &thread), [a.clone()], "B neither replaces nor settles A");
    assert!(crew.store.owes(&thread).unwrap(), "A still owes its outcome");
    // A restart while A is owed; then A's helper ends and no turn follows.
    l.restart();
    let crew = l.crew();
    assert_eq!(owed(&crew.store, &thread), [a.clone()]);
    l.set_item(&thread, &helper, "completed");
    for _ in 0..2 { l.pass().await; }
    for _ in 0..2 { l.crew_pass(&crew).await; }
    let got = terminal(&l);
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[1].0, format!("terminal:{thread}:{a}:completed"));
    assert!(got[1].1.contains("ended without reporting an outcome.") && !got[1].1.contains("V18 eval") && !got[1].1.contains("B config"), "{}", got[1].1);
    assert!(owed(&crew.store, &thread).is_empty() && !crew.store.owes(&thread).unwrap());
    for _ in 0..2 { l.pass().await; l.crew_pass(&crew).await; }
    l.restart();
    let crew = l.crew();
    for _ in 0..2 { l.pass().await; l.crew_pass(&crew).await; }
    let got = terminal(&l);
    assert_eq!(got.len(), 2, "each once: {got:?}");
    assert_eq!(got.iter().filter(|(id, _)| id.contains(&format!(":{a}:"))).count(), 1);
    assert_eq!(got.iter().filter(|(id, _)| id.contains(&format!(":{b}:"))).count(), 1);
}

/// bed-1215 (bug note 2026-12-15T00-44-34: "Jarvis replacement ready in TrainingLab thread 00:39, V10 still running. No
/// separate handoff reached relay before Toby asked at 00:44"): a direct task's turn names its report page, which is
/// written only after the turn ended, while an unrelated sub-job runs on. Held while the page is missing; the pass after
/// it exists delivers the turn at once, naming the sub-job, once; the worker's final result still follows on its own.
/// After a restart (no memory of the held run's page), the held turn's reply is read once more and goes out the same way.
#[tokio::test]
async fn bed1215_a_report_page_written_after_the_held_reply_goes_out_once_when_ready_and_after_a_restart() {
    let mut l = Lab::new().await;
    let terminal = |l: &Lab, task: &str| -> Vec<(String, String)> {
        l.deliveries().into_iter().filter(|(id, _)| id.starts_with(&format!("terminal:{task}:"))).collect()
    };
    // Ready later, in the same process.
    let task = l.delegate("Jarvis replacement and V10").await;
    let page = l.dir.path().join("jarvis-late-20261215.html");
    let v10 = l.item(&task, "subagent", "running", "", json!({"title":"Build and run V10 local data preparation"}));
    l.reply(&task, &format!("The replacement Jarvis report renders to `{}`; V10 preparation continues.", page.display()), "completed");
    l.pass().await;
    l.pass().await;
    assert!(terminal(&l, &task).is_empty(), "held for V10 while the page is not written: {:?}", l.deliveries());
    std::fs::write(&page, "<!doctype html><title>Jarvis</title><p>Static.</p>").unwrap();
    l.pass().await;
    let got = terminal(&l, &task);
    assert_eq!(got.len(), 1, "the page exists: delivered at once: {got:?}");
    assert!(got[0].1.contains(&page.display().to_string()), "{}", got[0].1);
    assert!(got[0].1.contains("'Build and run V10 local data preparation'"), "the sub-job still running is named: {}", got[0].1);
    for _ in 0..3 { l.pass().await; }
    assert_eq!(terminal(&l, &task).len(), 1, "told once: {:?}", l.deliveries());
    // The final outcome: V10 ends, T3's hand-over turn reports it, once.
    l.set_item(&task, &v10, "completed");
    l.new_run(&task);
    l.item(&task, "notification", "completed", "Subagent \"Build and run V10 local data preparation\" finished", json!({}));
    l.reply(&task, "V10 local data preparation finished: 102,015 rows.", "completed");
    for _ in 0..3 { l.pass().await; }
    let got = terminal(&l, &task);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[1].1.contains("V10 local data preparation finished") && !got[1].1.contains("jarvis-late-20261215"), "{}", got[1].1);

    // Ready across a restart: held before it, the page written while Heimdall was down.
    let task2 = l.delegate("Report across a restart").await;
    let page2 = l.dir.path().join("restart-report-20261215.html");
    l.item(&task2, "subagent", "running", "", json!({"title":"Long unrelated render"}));
    l.reply(&task2, &format!("The report renders to `{}` when the data lands.", page2.display()), "completed");
    l.pass().await;
    l.pass().await;
    assert!(terminal(&l, &task2).is_empty(), "{:?}", l.deliveries());
    l.restart();
    std::fs::write(&page2, "<!doctype html><title>Report</title>").unwrap();
    l.pass().await;
    let got = terminal(&l, &task2);
    assert_eq!(got.len(), 1, "read again after the restart: {got:?}");
    assert!(got[0].1.contains(&page2.display().to_string()) && got[0].1.contains("'Long unrelated render'"), "{}", got[0].1);
    for _ in 0..3 { l.pass().await; }
    assert_eq!(terminal(&l, &task2).len(), 1, "told once after the restart: {:?}", l.deliveries());
}

#[tokio::test]
async fn dec20_released_report_without_a_notice_retries_once_after_restart() {
    let mut l = Lab::new().await;
    let task = l.delegate("Prepare a report and a longer job").await;
    let page = l.dir.path().join("ready.html");
    l.item(&task, "subagent", "running", "", json!({"title":"Long unrelated render"}));
    l.reply(&task, &format!("Report at `{}`", page.display()), "completed");
    l.pass().await;
    assert!(l.deliveries().is_empty());
    std::fs::write(&page, "<!doctype html><title>Ready</title>").unwrap();
    // Simulate exit after releasing, before terminal_notice records anything.
    assert_eq!(rusqlite::Connection::open(l.dir.path().join("workers.db")).unwrap()
        .execute("UPDATE held SET state='released' WHERE thread=?", [&task]).unwrap(), 1);
    l.restart();
    for _ in 0..3 { l.pass().await; }
    let got = l.deliveries();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].1.contains("ready.html") && got[0].1.contains("Long unrelated render"));
}
