//! Copying T3 threads into the journal as they happen: the relay thread and every crewmate thread, read through T3's
//! thread-read API (`t3_thread_read`, activity view), from a durable position per thread (design facts §2).
//!
//! - Only finished items are written. A page stops at the first item of the thread's active run that has not reached a
//!   terminal status; the next pass reads it again once it ends, so stream fragments never reach the journal. An item
//!   left unfinished by a run that is over (T3 keeps such stale `running` items) is written with the status it has.
//! - A thread never read is read from its first item (`afterPosition: -1`; without a position T3 answers its newest
//!   page).
//! - Truncated text is joined by `itemId` + `textOffset` before the item is written; a continuation T3 does not
//!   complete leaves the record marked `data.t3.text_incomplete`.
//! - Harness, account and model come from the item's own run (`recentRuns`), so a backlog read after a switch is
//!   attributed to the run that did it, and a change between runs is a `harness` record.
//! - The cursor is saved only after the records it covers are flushed to the device.
//! - Every record is keyed `t3:<thread>:<itemId>` (`:call` / `:result` when one item gives two), so a pass repeated
//!   after a crash between the append and the cursor save writes nothing twice.
//! - When to read is [`Schedule`]'s job: when a run ends, when Heimdall sends into the thread, every 5 s while a run is
//!   active, and once a minute otherwise (a run Toby starts by typing in T3 is found by that minute's read).

use crate::images::{self, ImageSink};
use crate::{JournalWrite, Kind, Record};
use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// T3's `t3_thread_read`, as the app's T3 client calls it (a fake in tests).
#[async_trait::async_trait]
pub trait ThreadReader: Send + Sync {
    async fn read(&self, args: Value) -> Result<Value>;
}

/// Items per page and characters per item. T3 documents `maxCharsPerItem` up to 20 000; twenty such items stay well
/// inside the app's T3 transport bound (4 MiB, `crates/t3/src/client.rs`), and a page that still exceeds it is read
/// again with half the items.
pub const PAGE_ITEMS: u64 = 20;
pub const ITEM_CHARS: u64 = 20_000;
/// Runs read with each page (T3's maximum): each item's harness, account and model come from its own run.
pub const RUN_LIMIT: u64 = 50;
/// Pages per pass at most; a pass that stops here says `more` and the schedule runs the next one at once.
pub const PASS_PAGES: usize = 50;
/// A single item's text is joined up to this size; T3 itself caps tool output near 1 MB.
const ITEM_CAP: usize = 16 * 1024 * 1024;

/// One T3 timeline item, from the activity view (live capture) or T3's database (salvage, which also knows tool
/// names, exit codes and start/end times the activity text drops).
#[derive(Clone, Debug, Default)]
pub struct T3Item {
    pub thread: String,
    pub item_id: String,
    pub run: Option<String>,
    pub position: Option<u64>,
    /// T3's item type: `assistant_message`, `reasoning`, `dynamic_tool`, `command_execution`, …
    pub kind: String,
    pub status: String,
    /// Wall ms (the item's update time; completion time when known).
    pub t: u64,
    pub created_by: Option<String>,
    pub creation_source: Option<String>,
    pub sender_thread: Option<String>,
    pub message_id: Option<String>,
    pub title: Option<String>,
    pub text: String,
    pub tool: Option<String>,
    pub input: Option<Value>,
    pub output: Option<Value>,
    pub exit_code: Option<i64>,
    pub started: Option<u64>,
    pub completed: Option<u64>,
    /// Every other field T3 holds for the item (salvage from its database), kept in `data.t3.fields`.
    pub extra: Value,
}

/// Who and what produced a thread's items.
#[derive(Clone, Debug, Default)]
pub struct Source {
    /// `agent` for the relay, `crew:<name>` for a crewmate.
    pub actor: String,
    pub harness: Option<String>,
    pub account: Option<String>,
    pub model: Option<String>,
    /// A lab drill thread (salvage tags them).
    pub lab: bool,
}

/// Terminal item statuses (`crates/t3/src/observer.rs` `TERMINAL`, with T3's other spellings).
pub fn terminal(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "interrupted" | "cancelled" | "canceled" | "rolled_back" | "declined" | "skipped")
}

/// Item statuses that mean "not finished yet" (salvage skips nothing; kept for readers).
pub fn unfinished(status: &str) -> bool {
    !terminal(status)
}

/// Whether an item can be written now. A terminal item always; any other status (running, waiting on an approval, one
/// T3 adds later) waits only while its own run is the thread's active run, else it is stale and written as it is.
pub fn ready(status: &str, streaming: bool, run: Option<&str>, active_run: Option<&str>, thread_active: bool) -> bool {
    if terminal(status) && !streaming {
        return true;
    }
    match (active_run, run) {
        (Some(a), Some(r)) => r != a,
        (Some(_), None) => false,
        (None, _) => !thread_active,
    }
}

/// Thread statuses with a run going.
pub fn thread_active(thread: &Value) -> bool {
    !thread["activeRunId"].is_null() || matches!(thread["status"].as_str().unwrap_or(""), "running" | "preparing" | "queued" | "starting")
}

/// T3's provider instance id names the harness and the account: `claudeAgent` is Claude Code on the first account,
/// `claudeAgent_claude_code_2` the second. Returns (harness driver, instance id as the account).
pub fn harness_of(instance: Option<String>) -> (Option<String>, Option<String>) {
    let driver = instance.as_deref().map(|i| i.split('_').next().unwrap_or(i).to_owned());
    (driver, instance)
}

/// RFC 3339 text or a number of ms.
pub fn time_ms(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    v.as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|d| d.timestamp_millis().max(0) as u64)
}

fn s(v: &Value) -> Option<String> {
    v.as_str().filter(|x| !x.is_empty()).map(str::to_owned)
}

impl T3Item {
    /// An activity-view item whose text is already whole.
    pub fn from_activity(thread: &str, raw: &Value, text: String) -> T3Item {
        let kind = raw["type"].as_str().unwrap_or("").to_owned();
        let mut item = T3Item {
            thread: thread.to_owned(),
            item_id: s(&raw["itemId"]).unwrap_or_else(|| format!("pos{}", raw["position"])),
            run: s(&raw["runId"]),
            position: raw["position"].as_u64(),
            status: raw["status"].as_str().unwrap_or("").to_owned(),
            t: time_ms(&raw["updatedAt"]).or_else(|| time_ms(&raw["createdAt"])).unwrap_or(0),
            created_by: s(&raw["createdBy"]),
            creation_source: s(&raw["creationSource"]),
            sender_thread: s(&raw["senderThreadId"]),
            message_id: s(&raw["messageId"]),
            title: s(&raw["title"]),
            kind,
            text,
            ..T3Item::default()
        };
        match item.kind.as_str() {
            // Pretty JSON of {toolName, input, output}: input and result both complete.
            "dynamic_tool" => {
                if let Ok(v) = serde_json::from_str::<Value>(&item.text) {
                    item.tool = s(&v["toolName"]);
                    item.input = Some(v["input"].clone());
                    item.output = Some(v["output"].clone());
                }
            }
            // "$ <input>\n<output>"; the exit code is not in the activity view.
            "command_execution" => {
                let body = item.text.strip_prefix("$ ").unwrap_or(&item.text);
                let (cmd, out) = body.split_once('\n').unwrap_or((body, ""));
                item.tool = Some("shell".into());
                item.input = Some(Value::String(cmd.to_owned()));
                item.output = Some(Value::String(out.to_owned()));
            }
            "web_search" => {
                if let Ok(v) = serde_json::from_str::<Value>(&item.text) {
                    item.tool = Some("web_search".into());
                    item.input = Some(v["patterns"].clone());
                    item.output = Some(v["results"].clone());
                }
            }
            _ => {}
        }
        item
    }

    fn key(&self, suffix: &str) -> String {
        format!("t3:{}:{}{suffix}", self.thread, self.item_id)
    }
}

/// The journal records of one finished T3 item.
pub fn records_of(item: &T3Item, src: &Source, sink: &dyn ImageSink) -> Result<Vec<Record>> {
    let meta: Value = {
        let mut m = json!({"type": item.kind, "status": item.status});
        for (k, v) in [
            ("title", &item.title),
            ("message_id", &item.message_id),
            ("created_by", &item.created_by),
            ("creation_source", &item.creation_source),
            ("sender_thread", &item.sender_thread),
        ] {
            if let Some(v) = v {
                m[k] = json!(v);
            }
        }
        if let Some(t) = item.started {
            m["started"] = json!(t);
        }
        if let Some(t) = item.completed {
            m["completed"] = json!(t);
        }
        if src.lab {
            m["lab"] = json!(true);
        }
        if item.extra.as_object().is_some_and(|o| !o.is_empty()) {
            let mut extra = item.extra.clone();
            let refs = images::strip(&mut extra, sink)?;
            m["fields"] = extra;
            if !refs.is_empty() {
                m["field_images"] = json!(refs);
            }
        }
        m
    };
    let base = |suffix: &str, kind: Kind, actor: &str| Record {
        thread: Some(item.thread.clone()),
        run: item.run.clone(),
        pos: item.position,
        harness: src.harness.clone(),
        account: src.account.clone(),
        model: src.model.clone(),
        ..Record::at(item.key(suffix), item.t, kind, actor)
    };
    let agent = if src.actor.is_empty() { "agent" } else { src.actor.as_str() };
    let mut out = Vec::new();
    match item.kind.as_str() {
        "user_message" => {
            // Toby typing in T3, or a message Heimdall or another thread put into this one.
            let sender = match item.created_by.as_deref() {
                Some("user") | None => "toby",
                _ if item.sender_thread.is_some() => "agent",
                _ => "heimdall",
            };
            // A crewmate's thread keeps its own actor whoever wrote into it (integration review 21 Nov, F17: the sender
            // replaced `crew:<name>`, so a crewmate's brief read as the relay's conversation); the sender is kept.
            let actor = if src.actor.starts_with("crew:") { src.actor.as_str() } else { sender };
            let (text, refs) = text_with_images(&item.text, sink)?;
            out.push(Record { text, refs, data: json!({"t3": meta, "from": sender}), ..base("", Kind::UserMessage, actor) });
        }
        "assistant_message" => out.push(Record { text: item.text.clone(), data: json!({"t3": meta}), ..base("", Kind::AgentMessage, agent) }),
        "reasoning" => {
            let opaque = item.text.trim().is_empty();
            let data = if opaque { json!({"t3": meta, "opaque": true}) } else { json!({"t3": meta}) };
            out.push(Record { text: item.text.clone(), data, ..base("", Kind::Reasoning, agent) });
        }
        "dynamic_tool" | "command_execution" | "web_search" | "file_search" if item.input.is_some() || item.output.is_some() => {
            let tool = item.tool.clone().unwrap_or_else(|| item.kind.clone());
            let mut input = item.input.clone().unwrap_or(Value::Null);
            let mut refs = images::strip(&mut input, sink)?;
            out.push(Record { text: as_text(&input), refs: std::mem::take(&mut refs), data: json!({"tool": tool, "input": input, "t3": meta}), ..base(":call", Kind::ToolCall, agent) });
            let mut output = item.output.clone().unwrap_or(Value::Null);
            // A tool result that is JSON in a string (MCP content) gets its images out too.
            if let Value::String(text) = &output {
                let (v, r) = images::strip_text(text, sink)?;
                if !r.is_empty() {
                    output = v;
                    refs = r;
                }
            }
            refs.extend(images::strip(&mut output, sink)?);
            let mut data = json!({"tool": tool, "output": output, "t3": meta});
            if let Some(code) = item.exit_code {
                data["exit_code"] = json!(code);
            }
            if item.status == "failed" {
                data["is_error"] = json!(true);
            }
            out.push(Record { text: as_text(&data["output"]), refs, data, ..base(":result", Kind::ToolResult, "tool") });
        }
        "compaction" => out.push(Record { text: item.text.clone(), data: json!({"t3": meta}), ..base("", Kind::Compaction, "t3") }),
        "error" => out.push(Record { text: item.text.clone(), data: json!({"t3": meta}), ..base("", Kind::Error, "t3") }),
        "subagent" => {
            let (text, refs) = text_with_images(&item.text, sink)?;
            out.push(Record { text, refs, data: json!({"tool": "subagent", "t3": meta}), ..base(":result", Kind::ToolResult, "tool") });
        }
        "file_change" => out.push(Record { text: item.text.clone(), data: json!({"tool": "file_change", "t3": meta}), ..base(":call", Kind::ToolCall, agent) }),
        other => {
            let (text, refs) = text_with_images(&item.text, sink)?;
            out.push(Record { text, refs, data: json!({"t3": meta}), ..base("", Kind::Other(other.to_owned()), "t3") });
        }
    }
    for r in &mut out {
        images::strip_record(r, sink)?;
        crate::redact::redact_record(r);
    }
    Ok(out)
}

fn text_with_images(text: &str, sink: &dyn ImageSink) -> Result<(String, Vec<Value>)> {
    let (v, refs) = images::strip_text(text, sink)?;
    Ok(if refs.is_empty() { (text.to_owned(), refs) } else { (v.to_string(), refs) })
}

fn as_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// A thread's durable capture position and the harness and model last seen on it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cursor {
    /// The position of the last item written; the next read starts after it.
    pub pos: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// Positions per thread in one small JSON file (`<data>/journal/cursors.json`), replaced atomically.
pub struct Cursors {
    path: PathBuf,
    map: Mutex<BTreeMap<String, Cursor>>,
}

impl Cursors {
    pub fn open(path: PathBuf) -> Result<Cursors> {
        let map = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).with_context(|| format!("journal cursors {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Cursors { path, map: Mutex::new(map) })
    }
    pub fn get(&self, thread: &str) -> Cursor {
        self.map.lock().unwrap().get(thread).cloned().unwrap_or_default()
    }
    /// Saves `thread`'s cursor; the one in memory changes only once the file holds it.
    pub fn set(&self, thread: &str, c: Cursor) -> Result<()> {
        let mut map = self.map.lock().unwrap();
        if map.get(thread) == Some(&c) {
            return Ok(());
        }
        let mut next = map.clone();
        next.insert(thread.to_owned(), c);
        let bytes = serde_json::to_vec_pretty(&next)?;
        let dir = self.path.parent().map(PathBuf::from).unwrap_or_default();
        crate::writer::private_dir(&dir)?;
        let tmp = self.path.with_extension("json.tmp");
        {
            let f = crate::writer::private_file(&tmp)?;
            use std::io::Write;
            (&f).write_all(&bytes)?;
            crate::writer::full_sync(&f)?;
        }
        std::fs::rename(&tmp, &self.path)?;
        if let Ok(d) = std::fs::File::open(&dir) {
            let _ = d.sync_all();
        }
        *map = next;
        Ok(())
    }
}

/// What one pass over a thread did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pass {
    /// Records appended (duplicates skipped are not counted).
    pub written: usize,
    /// Items read and finished.
    pub items: usize,
    /// A run is going on the thread: read again in 5 s.
    pub active: bool,
    /// The pass stopped at an unfinished item.
    pub waiting: bool,
    /// The pass stopped at its page bound with more to read.
    pub more: bool,
}

pub struct Capture {
    journal: Arc<dyn JournalWrite>,
    images: Arc<dyn ImageSink>,
    cursors: Cursors,
}

impl Capture {
    pub fn new(journal: Arc<dyn JournalWrite>, images: Arc<dyn ImageSink>, cursors: Cursors) -> Capture {
        Capture { journal, images, cursors }
    }
    pub fn cursor(&self, thread: &str) -> Cursor {
        self.cursors.get(thread)
    }

    /// Reads `thread` from its cursor and writes every finished item. `actor` is `agent` for the relay and
    /// `crew:<name>` for a crewmate. Progress made before an error is kept.
    pub async fn pass(&self, t3: &dyn ThreadReader, thread: &str, actor: &str) -> Result<Pass> {
        let mut cursor = self.cursors.get(thread);
        let saved = cursor.clone();
        let mut pass = Pass::default();
        let r = self.pages(t3, thread, actor, &mut cursor, &mut pass).await;
        if cursor != saved {
            self.save(thread, &cursor)?;
        }
        r.map(|()| pass)
    }

    async fn pages(&self, t3: &dyn ThreadReader, thread: &str, actor: &str, cursor: &mut Cursor, pass: &mut Pass) -> Result<()> {
        let mut limit = PAGE_ITEMS;
        let mut pages = 0;
        while pages < PASS_PAGES {
            // A thread never read starts at its first item: without a position T3 answers the newest page.
            let after = cursor.pos.map_or(-1, |p| p as i64);
            let args = json!({"threadId":thread,"view":"activity","afterPosition":after,"limit":limit,"maxCharsPerItem":ITEM_CHARS,"runLimit":RUN_LIMIT});
            let page = match t3.read(args).await {
                Ok(p) => p,
                Err(e) if limit > 1 && too_big(&e) => {
                    limit = (limit / 2).max(1);
                    continue;
                }
                Err(e) => return Err(e),
            };
            pages += 1;
            let t = &page["thread"];
            pass.active = thread_active(t);
            let active_run = s(&t["activeRunId"]);
            let runs = run_sources(&page, actor);
            let items = page["items"].as_array().cloned().unwrap_or_default();
            let before = cursor.pos;
            for raw in &items {
                let Some(at) = raw["position"].as_u64() else { continue };
                if cursor.pos.is_some_and(|p| at <= p) {
                    continue;
                }
                let status = raw["status"].as_str().unwrap_or("");
                let run = s(&raw["runId"]);
                if !ready(status, raw["streaming"] == true, run.as_deref(), active_run.as_deref(), pass.active) {
                    pass.waiting = true;
                    break;
                }
                let (text, whole) = self.whole_text(t3, thread, raw).await?;
                let item = T3Item::from_activity(thread, raw, text);
                let src = run.as_ref().and_then(|r| runs.get(r).cloned()).unwrap_or_else(|| Source { actor: actor.to_owned(), ..Source::default() });
                self.note_switch(thread, cursor, &src, &item)?;
                // Round 3 review (sol B1): an item of a forgotten range stores no image again (its records would be
                // dropped by the writer, its screenshots left behind in the image store).
                let tool = matches!(item.kind.as_str(), "dynamic_tool" | "command_execution");
                let probe = if tool { records_of(&item, &src, &crate::images::NoImages)? } else { vec![] };
                if !probe.is_empty() && probe.iter().all(|r| self.journal.forgotten(r)) {
                    pass.items += 1;
                    cursor.pos = Some(at);
                    continue;
                }
                for mut r in records_of(&item, &src, self.images.as_ref())? {
                    if !whole {
                        r.data["t3"]["text_incomplete"] = json!(true);
                    }
                    if self.journal.append(r)? {
                        pass.written += 1;
                    }
                }
                pass.items += 1;
                cursor.pos = Some(at);
            }
            if cursor.pos != before {
                self.save(thread, cursor)?;
            }
            // A page that moved nothing ends the pass even when T3 says there is more (never 50 reads of one page).
            if pass.waiting || page["hasMore"] != true || items.is_empty() || cursor.pos == before {
                return Ok(());
            }
        }
        pass.more = true;
        Ok(())
    }

    /// The cursor saved after the records it covers are on the device.
    fn save(&self, thread: &str, cursor: &Cursor) -> Result<()> {
        self.journal.sync()?;
        self.cursors.set(thread, cursor.clone())
    }

    /// A harness, account or model different from the previous item's becomes a `harness` record, stamped at the
    /// first item of the new run.
    fn note_switch(&self, thread: &str, cursor: &mut Cursor, src: &Source, item: &T3Item) -> Result<()> {
        let differs = |new: &Option<String>, old: &Option<String>| new.is_some() && old.is_some() && new != old;
        if differs(&src.harness, &cursor.harness) || differs(&src.account, &cursor.account) || differs(&src.model, &cursor.model) {
            let key = format!(
                "t3:{thread}:harness:{}:{}:{}:{}",
                item.run.as_deref().unwrap_or(""),
                src.harness.as_deref().unwrap_or(""),
                src.account.as_deref().unwrap_or(""),
                src.model.as_deref().unwrap_or("")
            );
            let r = Record {
                thread: Some(thread.to_owned()),
                run: item.run.clone(),
                harness: src.harness.clone(),
                account: src.account.clone(),
                model: src.model.clone(),
                data: json!({"from": {"harness": cursor.harness, "account": cursor.account, "model": cursor.model}, "to": {"harness": src.harness, "account": src.account, "model": src.model}, "run": item.run}),
                ..Record::at(key, item.t, Kind::Harness, "t3")
            };
            self.journal.append(r)?;
        }
        if src.harness.is_some() {
            cursor.harness = src.harness.clone();
        }
        if src.model.is_some() {
            cursor.model = src.model.clone();
        }
        if src.account.is_some() {
            cursor.account = src.account.clone();
        }
        Ok(())
    }

    /// An item's whole text, continued while T3 cut it off, and whether it is whole: a continuation that is missing,
    /// names another item, adds nothing or goes backwards (or text past [`ITEM_CAP`]) stops with what was read.
    async fn whole_text(&self, t3: &dyn ThreadReader, thread: &str, raw: &Value) -> Result<(String, bool)> {
        let mut text = raw["text"].as_str().unwrap_or("").to_owned();
        let mut item = raw.clone();
        while item["textTruncated"] == true {
            let Some(offset) = item["nextTextOffset"].as_u64().filter(|_| text.len() <= ITEM_CAP) else { return Ok((text, false)) };
            let r = t3
                .read(json!({"threadId":thread,"view":"activity","itemId":item["itemId"],"textOffset":offset,"limit":1,"maxCharsPerItem":ITEM_CHARS,"runLimit":1}))
                .await?;
            let Some(next) = r["items"].as_array().and_then(|a| a.first()).cloned() else { return Ok((text, false)) };
            let chunk = next["text"].as_str().unwrap_or("");
            let stuck = next["textTruncated"] == true && next["nextTextOffset"].as_u64().is_none_or(|n| n <= offset);
            if next["itemId"] != raw["itemId"] || chunk.is_empty() || stuck {
                return Ok((text, false));
            }
            text.push_str(chunk);
            item = next;
        }
        Ok((text, true))
    }
}

/// T3's transport bound or a page too big for it: read again with fewer items.
fn too_big(e: &anyhow::Error) -> bool {
    let m = format!("{e:#}");
    m.contains("transport bound") || m.contains("exceeds bound") || m.contains("smaller pages")
}

/// Each recent run's harness, account and model (`recentRuns`); the thread's own fields stand in for its latest run
/// when that run does not carry them. Runs older than [`RUN_LIMIT`] get none rather than a wrong one.
fn run_sources(page: &Value, actor: &str) -> HashMap<String, Source> {
    let t = &page["thread"];
    let thread_instance = s(&t["providerInstanceId"]).or_else(|| s(&t["provider"]));
    let thread_model = s(&t["model"]);
    let thread_account = s(&t["account"]).or_else(|| s(&t["accountLabel"]));
    let latest = s(&t["latestRunId"]);
    let mut out = HashMap::new();
    for r in page["recentRuns"].as_array().into_iter().flatten() {
        let Some(id) = s(&r["runId"]) else { continue };
        let is_latest = latest.as_deref() == Some(id.as_str());
        let instance = s(&r["providerInstanceId"]).or_else(|| s(&r["provider"])).or_else(|| thread_instance.clone().filter(|_| is_latest));
        let (harness, instance) = harness_of(instance);
        let model = s(&r["executedModel"]).or_else(|| s(&r["model"])).or_else(|| thread_model.clone().filter(|_| is_latest));
        let account = s(&r["account"]).or_else(|| s(&r["accountLabel"])).or_else(|| thread_account.clone().filter(|_| is_latest)).or(instance);
        out.insert(id, Source { actor: actor.to_owned(), harness, account, model, lab: false });
    }
    if let Some(id) = latest {
        out.entry(id).or_insert_with(|| {
            let (harness, instance) = harness_of(thread_instance);
            Source { actor: actor.to_owned(), harness, account: thread_account.or(instance), model: thread_model, lab: false }
        });
    }
    out
}

/// While a run is active, a thread is read this often.
pub const ACTIVE_EVERY_MS: u64 = 5_000;
/// An idle thread is read this often (a run started from T3 itself is found within it).
pub const IDLE_EVERY_MS: u64 = 60_000;

/// After a failed read the thread waits this long, doubling per failure up to [`FAIL_MAX_MS`].
pub const FAIL_FIRST_MS: u64 = 5_000;
pub const FAIL_MAX_MS: u64 = 600_000;

#[derive(Clone, Debug, Default)]
struct Followed {
    actor: String,
    active: bool,
    due: bool,
    last: u64,
    /// Events (`sent`, `run_ended`) seen; one arriving during a pass keeps the thread due after it.
    signals: u64,
    failures: u32,
    /// Read until caught up once more, then dropped (an archived relay, a retired crewmate).
    retire: bool,
}

/// Which followed threads to read now. Pure: the app feeds it events and the time.
#[derive(Default)]
pub struct Schedule {
    threads: BTreeMap<String, Followed>,
    /// Retired threads read to the end and dropped: a `retire` of one again (discovery lists every archived relay and
    /// retired crewmate on each pass) changes nothing until it is followed again (integration review 21 Nov, F20: each
    /// was read once a minute for good).
    dropped: std::collections::BTreeSet<String>,
}

impl Schedule {
    /// Follow `thread` (read at once); `actor` as for [`Capture::pass`].
    pub fn follow(&mut self, thread: &str, actor: &str) {
        self.dropped.remove(thread);
        let f = self.threads.entry(thread.to_owned()).or_default();
        f.retire = false;
        if f.actor != actor {
            f.actor = actor.to_owned();
            f.due = true;
        }
    }
    /// Read `thread` until it is caught up, then stop following it (unknown threads are followed for that).
    pub fn retire(&mut self, thread: &str, actor: &str) {
        if self.dropped.contains(thread) {
            return;
        }
        let f = self.threads.entry(thread.to_owned()).or_insert_with(|| Followed { actor: actor.to_owned(), due: true, ..Followed::default() });
        f.retire = true;
    }
    pub fn unfollow(&mut self, thread: &str) {
        self.threads.remove(thread);
    }
    pub fn followed(&self) -> Vec<(String, String)> {
        self.threads.iter().map(|(t, f)| (t.clone(), f.actor.clone())).collect()
    }
    /// Heimdall sent a message into the thread: a run starts.
    pub fn sent(&mut self, thread: &str) {
        if let Some(f) = self.threads.get_mut(thread) {
            f.due = true;
            f.active = true;
            f.signals += 1;
        }
    }
    /// Heimdall handed input to every thread of `actor` (the relay: `agent`) without naming the thread.
    pub fn sent_actor(&mut self, actor: &str) {
        for f in self.threads.values_mut().filter(|f| f.actor == actor) {
            f.due = true;
            f.active = true;
            f.signals += 1;
        }
    }
    /// A run on the thread ended (`t3_thread_wait` returned).
    pub fn run_ended(&mut self, thread: &str) {
        if let Some(f) = self.threads.get_mut(thread) {
            f.due = true;
            f.signals += 1;
        }
    }
    /// Threads to read now, with their actor.
    pub fn due(&self, now: u64) -> Vec<(String, String)> {
        self.threads
            .iter()
            .filter(|(_, f)| {
                let every = if f.failures > 0 {
                    (FAIL_FIRST_MS << (f.failures - 1).min(16)).min(FAIL_MAX_MS)
                } else if f.active {
                    ACTIVE_EVERY_MS
                } else {
                    IDLE_EVERY_MS
                };
                (f.due && f.failures == 0) || now.saturating_sub(f.last) >= every
            })
            .map(|(t, f)| (t.clone(), f.actor.clone()))
            .collect()
    }
    /// The thread's event count, taken before a pass and handed back to [`Schedule::done`].
    pub fn ticket(&self, thread: &str) -> u64 {
        self.threads.get(thread).map_or(0, |f| f.signals)
    }
    /// Record a pass's outcome (`None` when it failed: tried again after a growing wait). An event that arrived since
    /// `ticket` keeps the thread due.
    pub fn done(&mut self, thread: &str, ticket: u64, pass: Option<&Pass>, now: u64) {
        let Some(f) = self.threads.get_mut(thread) else { return };
        f.last = now;
        let signalled = f.signals != ticket;
        match pass {
            Some(p) => {
                f.failures = 0;
                f.active = p.active || p.waiting || (signalled && f.active);
                f.due = p.more || signalled;
                if f.retire && !f.active && !f.due {
                    self.threads.remove(thread);
                    self.dropped.insert(thread.to_owned());
                }
            }
            None => {
                f.failures = f.failures.saturating_add(1);
                f.due = signalled;
            }
        }
    }
}
