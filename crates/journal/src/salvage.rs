//! One-off salvage of the conversation so far into the journal format: Pi's session file (`.jsonl`) and the relay
//! threads, read from a T3 database file (read-only; T3's database keeps tool names, exit codes and start/end times
//! that the activity view's text drops). Idempotent: every record has a stable key, and writing merges by key into the
//! output's day files, so a second run over the same inputs leaves the bytes unchanged.
//!
//! Nothing is dropped. Pi's own bookkeeping (`heimdall_effects`, `heimdall_receipt`, `heimdall_bridge`), its system
//! prompts, context edits and the relay mirror's `[Relayed: …]` lines are kept as `Other` kinds and reported as "did
//! not map" so a reader can tell them from the typed records.

use crate::capture::{harness_of, records_of, time_ms, Source, T3Item};
use crate::images::{self, ImageSink};
use crate::reader::{self, local_date};
use crate::{Kind, Record};
use anyhow::{Context, Result};
use chrono::{Local, NaiveTime, TimeZone};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

/// What a salvage produced, for the report.
#[derive(Debug, Default, serde::Serialize)]
pub struct Report {
    /// Source entries read, by source type (`pi:message.assistant`, `t3:dynamic_tool`, …).
    pub read: BTreeMap<String, usize>,
    /// Source entries that became only `Other` records (kept whole, no typed mapping), by source type.
    pub unmapped: BTreeMap<String, usize>,
    /// Source lines that did not parse.
    pub unreadable: usize,
}

impl Report {
    fn read(&mut self, what: &str) {
        *self.read.entry(what.to_owned()).or_default() += 1;
    }
    fn unmapped(&mut self, what: &str) {
        *self.unmapped.entry(what.to_owned()).or_default() += 1;
    }
}

fn s(v: &Value) -> Option<String> {
    v.as_str().filter(|x| !x.is_empty()).map(str::to_owned)
}

// ---------------------------------------------------------------------------------------------------------------
// Pi's session

/// Converts Pi's session file. Images go to `sink`.
pub fn pi_session(path: &Path, sink: &dyn ImageSink, report: &mut Report) -> Result<Vec<Record>> {
    let file = std::fs::File::open(path).with_context(|| format!("Pi session {}", path.display()))?;
    let mut out = Vec::new();
    for line in BufReader::new(file).split(b'\n') {
        let line = line?;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(e) = serde_json::from_slice::<Value>(&line) else {
            report.unreadable += 1;
            continue;
        };
        let from = out.len();
        pi_entry(&e, sink, report, &mut out)?;
        for r in &mut out[from..] {
            images::strip_record(r, sink)?;
            crate::redact::redact_record(r);
        }
    }
    Ok(out)
}

fn pi_entry(e: &Value, sink: &dyn ImageSink, report: &mut Report, out: &mut Vec<Record>) -> Result<()> {
    // An entry without an id is keyed by its content, so two of them never share `pi:`.
    let id = s(&e["id"]).unwrap_or_else(|| format!("noid-{}", &images::sha256(e.to_string().as_bytes())[..16]));
    let t = time_ms(&e["timestamp"]).unwrap_or(0);
    let typ = e["type"].as_str().unwrap_or("");
    let rec = |suffix: &str, kind: Kind, actor: &str| Record {
        harness: Some("pi".into()),
        data: json!({"pi": {"parent": e["parentId"]}}),
        ..Record::at(format!("pi:{id}{suffix}"), t, kind, actor)
    };
    match typ {
        "message" => {
            let m = &e["message"];
            let role = m["role"].as_str().unwrap_or("");
            report.read(&format!("pi:message.{role}"));
            match role {
                "user" => pi_user(e, &id, t, sink, out)?,
                "assistant" => {
                    let model = s(&m["model"]);
                    let blocks = m["content"].as_array().cloned().unwrap_or_default();
                    for (i, b) in blocks.iter().enumerate() {
                        let mut r = match b["type"].as_str().unwrap_or("") {
                            "text" => Record { text: b["text"].as_str().unwrap_or("").into(), ..rec(&format!(":{i}"), Kind::AgentMessage, "agent") },
                            "thinking" => {
                                let text = b["thinking"].as_str().unwrap_or("").to_owned();
                                let mut r = Record { text, ..rec(&format!(":{i}"), Kind::Reasoning, "agent") };
                                if r.text.trim().is_empty() {
                                    r.data["opaque"] = json!(true);
                                }
                                r.data["signature_chars"] = json!(b["thinkingSignature"].as_str().map_or(0, str::len));
                                r
                            }
                            "toolCall" => {
                                let call = s(&b["id"]).unwrap_or_else(|| format!("{id}:{i}"));
                                let mut input = b["arguments"].clone();
                                let refs = images::strip(&mut input, sink)?;
                                let mut r = Record { text: input.to_string(), refs, ..rec("", Kind::ToolCall, "agent") };
                                r.key = format!("pi:{call}:call");
                                r.data["tool"] = b["name"].clone();
                                r.data["input"] = input;
                                r
                            }
                            other => Record { text: b.to_string(), ..rec(&format!(":{i}"), Kind::Other(format!("pi_{other}")), "agent") },
                        };
                        r.model = model.clone();
                        r.data["pi"]["provider"] = m["provider"].clone();
                        if i == 0 {
                            for k in ["usage", "stopReason", "durationMs", "responseId", "thinkingLevel"] {
                                if !m[k].is_null() {
                                    r.data["pi"][k] = m[k].clone();
                                }
                            }
                        }
                        out.push(r);
                    }
                    if let Some(err) = s(&m["errorMessage"]) {
                        out.push(Record { text: err, model, ..rec(":error", Kind::Error, "agent") });
                    }
                }
                "toolResult" => {
                    let call = s(&m["toolCallId"]).unwrap_or_else(|| id.clone());
                    let mut content = m["content"].clone();
                    let mut refs = images::strip(&mut content, sink)?;
                    let mut details = m["details"].clone();
                    refs.extend(images::strip(&mut details, sink)?);
                    let text = content.as_array().map(|a| a.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n")).unwrap_or_default();
                    let mut r = Record { text, refs, ..rec("", Kind::ToolResult, "tool") };
                    r.key = format!("pi:{call}:result");
                    r.data["tool"] = m["toolName"].clone();
                    r.data["output"] = content;
                    r.data["is_error"] = m["isError"].clone();
                    r.data["duration_ms"] = m["durationMs"].clone();
                    if !details.is_null() {
                        r.data["details"] = details;
                    }
                    out.push(r);
                }
                other => {
                    // Pi's system prompt sections (`message.system`).
                    report.unmapped(&format!("pi:message.{other}"));
                    let text = m["content"].as_str().map(str::to_owned).unwrap_or_else(|| m["content"].to_string());
                    let mut r = Record { text, ..rec("", Kind::Other(format!("pi_{other}")), "heimdall") };
                    for k in ["toolsAdded", "toolsRemoved", "sections"] {
                        if !m[k].is_null() {
                            r.data["pi"][k] = m[k].clone();
                        }
                    }
                    out.push(r);
                }
            }
        }
        "custom_message" => {
            let text = e["content"].as_str().map(str::to_owned).unwrap_or_else(|| e["content"].to_string());
            if let Some(rest) = text.strip_prefix("[Heimdall notice: ") {
                report.read("pi:context.notice");
                let label = rest.split(']').next().unwrap_or("").to_owned();
                let mut r = Record { text: text.clone(), ..rec("", Kind::Notice, "heimdall") };
                r.data["label"] = json!(label);
                out.push(r);
            } else if text.starts_with("[Relayed") {
                // The relay mirror's flattened copy of input held for the relay; the relay thread holds the real item.
                report.read("pi:context.relayed");
                report.unmapped("pi:context.relayed");
                heard_lines(&text, t, out);
                out.push(Record { text, ..rec("", Kind::Other("relayed".into()), "heimdall") });
            } else {
                report.read("pi:context.other");
                out.push(Record { text, ..rec("", Kind::Notice, "heimdall") });
            }
        }
        "custom" => {
            let ct = e["customType"].as_str().unwrap_or("custom");
            report.read(&format!("pi:custom.{ct}"));
            report.unmapped(&format!("pi:custom.{ct}"));
            let mut data = e["data"].clone();
            let refs = images::strip(&mut data, sink)?;
            let mut r = Record { refs, ..rec("", Kind::Other(format!("pi_{ct}")), "heimdall") };
            r.data["pi"]["data"] = data;
            out.push(r);
        }
        "compaction" => {
            report.read("pi:compaction");
            let mut r = Record { text: e["summary"].as_str().unwrap_or("").into(), ..rec("", Kind::Compaction, "agent") };
            for k in ["tokensBefore", "firstKeptEntryId", "fromHook", "details", "usage"] {
                if !e[k].is_null() {
                    r.data["pi"][k] = e[k].clone();
                }
            }
            out.push(r);
        }
        "model_change" | "thinking_level_change" => {
            report.read(&format!("pi:{typ}"));
            let mut r = rec("", Kind::Harness, "heimdall");
            r.model = s(&e["modelId"]);
            r.data["to"] = json!({"provider": e["provider"], "model": e["modelId"], "thinking": e["thinkingLevel"]});
            r.data["change"] = json!(typ);
            out.push(r);
        }
        other => {
            report.read(&format!("pi:{other}"));
            report.unmapped(&format!("pi:{other}"));
            let mut entry = e.clone();
            let refs = images::strip(&mut entry, sink)?;
            let mut r = Record { refs, ..rec("", Kind::Other(format!("pi_{other}")), "heimdall") };
            r.data["pi"]["entry"] = entry;
            out.push(r);
        }
    }
    Ok(())
}

/// A delivery to Pi: what was sent, plus the transcript lines it carried (`heard`) and the wake instruction (`wake`).
fn pi_user(e: &Value, id: &str, t: u64, sink: &dyn ImageSink, out: &mut Vec<Record>) -> Result<()> {
    let mut content = e["message"]["content"].clone();
    let refs = images::strip(&mut content, sink)?;
    let text = match content.as_str() {
        Some(plain) => plain.to_owned(),
        None => content.as_array().map(|a| a.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n")).unwrap_or_default(),
    };
    let delivery = text.strip_prefix("[Heimdall delivery: ").and_then(|r| r.split_once(']')).map(|(d, _)| d.to_owned());
    heard_lines(&text, t, out);
    if let Some(at) = text.find("wake instruction:\n") {
        let instruction = text[at + "wake instruction:\n".len()..].trim().to_owned();
        out.push(Record { harness: Some("pi".into()), ..Record::at(format!("pi:{id}:wake"), t, Kind::Wake, "heimdall").text(instruction).data(json!({"delivery": delivery})) });
    }
    let mut r = Record { harness: Some("pi".into()), refs, ..Record::at(format!("pi:{id}"), t, Kind::Sent, "heimdall").text(text) };
    r.data = json!({"to": "pi", "delivery": delivery, "pi": {"parent": e["parentId"]}});
    if content.as_array().is_some_and(|a| a.iter().any(|b| b["type"] == "image")) {
        r.data["content"] = content;
    }
    out.push(r);
    Ok(())
}

/// Transcript lines `[HH:MM:SS Source · Speaker] words` in `text`, as `heard` records dated by the entry (`t`). Keyed
/// by their own content so the same line carried by several deliveries is one record.
thread_local! {
    static OWNER_NAMES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Runs `f` with `names` counted as the user's own label. Night 1203 (VM run B): alpha.2's transcripts label the user's
/// lines with the name chosen in Setup ("Tester"), or the internal `User` when none was chosen; the carry had filed
/// them under `speaker:<name>`.
pub fn with_owner_names<R>(names: &[String], f: impl FnOnce() -> R) -> R {
    OWNER_NAMES.with(|n| *n.borrow_mut() = names.iter().filter(|x| !x.trim().is_empty()).cloned().collect());
    let r = f();
    OWNER_NAMES.with(|n| n.borrow_mut().clear());
    r
}

/// The user's own label: the internal `User` (agent::identity::DEFAULT_USER in this edition) or a name given to
/// `with_owner_names`.
fn is_owner(speaker: &str) -> bool {
    speaker.eq_ignore_ascii_case("user") || OWNER_NAMES.with(|n| n.borrow().iter().any(|x| speaker.eq_ignore_ascii_case(x.trim())))
}

pub fn heard_lines(text: &str, t: u64, out: &mut Vec<Record>) {
    let entry = Local.timestamp_millis_opt(t as i64).single();
    for line in text.lines() {
        let Some((head, words)) = line.strip_prefix('[').and_then(|l| l.split_once("] ")) else { continue };
        let Some((clock, who)) = head.split_once(' ') else { continue };
        let Ok(time) = NaiveTime::parse_from_str(clock, "%H:%M:%S") else { continue };
        let Some((source, speaker)) = who.split_once(" · ") else { continue };
        let Some(entry) = entry else { continue };
        let mut at = entry.date_naive().and_time(time);
        if at > entry.naive_local() + chrono::Duration::seconds(60) {
            at -= chrono::Duration::days(1);
        }
        let Some(ms) = Local.from_local_datetime(&at).earliest().map(|d| d.timestamp_millis().max(0) as u64) else { continue };
        let key = format!("heard:{}", &images::sha256(format!("{ms}|{source}|{speaker}|{words}").as_bytes())[..32]);
        let actor = if is_owner(speaker) { "owner".to_owned() } else { format!("speaker:{speaker}") };
        out.push(Record::at(key, ms, Kind::Heard, &actor).text(words).data(json!({"source": source, "speaker": speaker})));
    }
}

// ---------------------------------------------------------------------------------------------------------------
// T3 threads from a T3 database file

const ENVELOPE: &[&str] = &[
    "id", "threadId", "runId", "nodeId", "providerThreadId", "providerTurnId", "nativeItemRef", "parentItemId", "ordinal", "status", "title",
    "startedAt", "completedAt", "updatedAt", "type", "messageId", "createdBy", "creationSource", "senderThreadId", "streaming",
];

/// Converts the given threads from a T3 database (opened read-only). `lab` threads (drills) are tagged.
pub fn t3_db(db_path: &Path, threads: &[String], sink: &dyn ImageSink, report: &mut Report) -> Result<Vec<Record>> {
    let db = rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("T3 database {}", db_path.display()))?;
    // T3 may be writing its live database: wait for its lock rather than fail.
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    let mut out = Vec::new();
    for thread in threads {
        // A thread that is not there is reported; any other database error stops the salvage (never counted as absent).
        let row = db.query_row("SELECT title, payload_json FROM orchestration_v2_projection_threads WHERE thread_id=?1", [thread], |r| {
            Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get::<_, Option<String>>(1)?.unwrap_or_default()))
        });
        let (title, tp) = match row {
            Ok(r) => r,
            Err(rusqlite::Error::QueryReturnedNoRows) => {
                report.unmapped("t3:thread not found");
                continue;
            }
            Err(e) => return Err(anyhow::Error::from(e).context(format!("T3 thread {thread}"))),
        };
        let tp: Value = serde_json::from_str(&tp).unwrap_or(Value::Null);
        let lab = lab_title(&title);
        // Runs: harness, account and model per run, and a `harness` record where they change.
        let mut runs: HashMap<String, (Option<String>, Option<String>, Option<String>)> = HashMap::new();
        let mut stmt = db.prepare("SELECT run_id, ordinal, provider_instance_id, payload_json, requested_at FROM orchestration_v2_projection_runs WHERE thread_id=?1 ORDER BY ordinal")?;
        let mut rows = stmt.query([thread])?;
        let mut last: Option<(Option<String>, Option<String>)> = None;
        while let Some(r) = rows.next()? {
            let run: String = r.get(0)?;
            let payload: Value = serde_json::from_str(&r.get::<_, Option<String>>(3)?.unwrap_or_default()).unwrap_or(Value::Null);
            let instance = r.get::<_, Option<String>>(2)?.or_else(|| s(&payload["modelSelection"]["instanceId"])).or_else(|| s(&tp["providerInstanceId"]));
            let model = s(&payload["modelSelection"]["model"]);
            let (harness, account) = harness_of(instance.clone());
            if let Some((pi, pm)) = &last {
                if *pi != instance || *pm != model {
                    let t = r.get::<_, Option<String>>(4)?.and_then(|at| time_ms(&json!(at))).unwrap_or(0);
                    out.push(Record {
                        thread: Some(thread.clone()),
                        run: Some(run.clone()),
                        harness: harness.clone(),
                        account: account.clone(),
                        model: model.clone(),
                        data: json!({"from": {"account": pi, "model": pm}, "to": {"account": instance, "model": model}}),
                        ..Record::at(format!("t3:{thread}:harness:{run}"), t, Kind::Harness, "t3")
                    });
                }
            }
            last = Some((instance, model.clone()));
            runs.insert(run, (harness, account, model));
        }
        let mut stmt = db.prepare(
            "SELECT i.turn_item_id, i.type, i.status, i.payload_json, p.ordinal FROM orchestration_v2_projection_turn_items i \
             LEFT JOIN orchestration_v2_turn_item_positions p ON p.thread_id=i.thread_id AND p.turn_item_id=i.turn_item_id \
             WHERE i.thread_id=?1 ORDER BY p.ordinal, i.ordinal",
        )?;
        let mut rows = stmt.query([thread])?;
        while let Some(r) = rows.next()? {
            let item_id: String = r.get(0)?;
            let typ: String = r.get(1)?;
            let status: String = r.get(2)?;
            let raw: Option<String> = r.get(3)?;
            let p: Value = match raw.as_deref().map(serde_json::from_str::<Value>) {
                Some(Ok(v)) => v,
                _ => {
                    report.unmapped("t3:payload unreadable");
                    Value::Null
                }
            };
            let position = r.get::<_, Option<i64>>(4)?.map(|o| o as u64);
            report.read(&format!("t3:{typ}"));
            let item = db_item(thread, &item_id, &typ, &status, &p, position);
            let (harness, account, model) = item.run.as_ref().and_then(|r| runs.get(r).cloned()).unwrap_or_default();
            let src = Source { actor: "agent".into(), harness, account, model, lab };
            let rs = records_of(&item, &src, sink)?;
            if rs.iter().all(|r| matches!(r.kind, Kind::Other(_))) {
                report.unmapped(&format!("t3:{typ}"));
            }
            out.extend(rs);
        }
    }
    Ok(out)
}

/// A T3 database item as the capture's item, with every field the activity view would drop kept in `extra`.
fn db_item(thread: &str, item_id: &str, typ: &str, status: &str, p: &Value, position: Option<u64>) -> T3Item {
    let mut extra: Map<String, Value> = p.as_object().cloned().unwrap_or_default();
    for k in ENVELOPE {
        extra.remove(*k);
    }
    let mut take = |k: &str| extra.remove(k);
    let mut item = T3Item {
        thread: thread.to_owned(),
        item_id: item_id.to_owned(),
        run: s(&p["runId"]),
        position,
        kind: typ.to_owned(),
        status: status.to_owned(),
        t: ["completedAt", "updatedAt", "createdAt", "startedAt"].iter().find_map(|k| time_ms(&p[*k])).unwrap_or(0),
        created_by: s(&p["createdBy"]),
        creation_source: s(&p["creationSource"]),
        sender_thread: s(&p["senderThreadId"]),
        message_id: s(&p["messageId"]),
        title: s(&p["title"]),
        started: time_ms(&p["startedAt"]),
        completed: time_ms(&p["completedAt"]),
        ..T3Item::default()
    };
    match typ {
        "user_message" | "assistant_message" | "reasoning" => item.text = take("text").and_then(|v| s(&v)).unwrap_or_default(),
        "dynamic_tool" => {
            item.tool = take("toolName").and_then(|v| s(&v));
            item.input = take("input");
            item.output = take("output");
        }
        "command_execution" => {
            item.tool = Some("shell".into());
            item.input = take("input");
            item.output = take("output");
            item.exit_code = take("exitCode").and_then(|v| v.as_i64());
        }
        "web_search" => {
            item.tool = Some("web_search".into());
            item.input = take("patterns");
            item.output = take("results");
        }
        "file_search" => {
            item.tool = Some("file_search".into());
            item.input = take("pattern");
            item.output = take("results");
        }
        "file_change" => {
            let name = take("fileName").and_then(|v| s(&v)).unwrap_or_default();
            let diff = take("diffStr").and_then(|v| s(&v)).unwrap_or_default();
            item.text = format!("{name}\n{diff}");
        }
        "subagent" => {
            item.text = s(&p["result"]).or_else(|| s(&p["progress"])).or_else(|| s(&p["prompt"])).unwrap_or_default();
        }
        "compaction" => item.text = take("summary").and_then(|v| s(&v)).unwrap_or_default(),
        "error" => item.text = s(&p["failure"]["message"]).unwrap_or_default(),
        "notification" => item.text = s(&p["summary"]).unwrap_or_default(),
        "system_notice" | "run_interrupt_request" | "run_interrupt_result" => item.text = s(&p["message"]).unwrap_or_default(),
        "checkpoint" => item.text = p["files"].to_string(),
        _ => item.text = Value::Object(extra.clone()).to_string(),
    }
    item.extra = Value::Object(extra);
    item
}

// ---------------------------------------------------------------------------------------------------------------
// Output

/// Merges `records` into the day files under `<out>/journal`, by key (a record already there with the same key is
/// replaced by the new one), each day sorted by time then key and written whole through a temp file. Returns the
/// bytes of each day file written.
pub fn write(out: &Path, records: Vec<Record>) -> Result<BTreeMap<chrono::NaiveDate, u64>> {
    let root = out.join("journal");
    // Never under a live writer: the app holds this lock while it runs.
    let _lock = crate::writer::lock_journal(&root)?;
    let mut by_day: BTreeMap<chrono::NaiveDate, Vec<Record>> = BTreeMap::new();
    for r in records {
        by_day.entry(local_date(r.t)).or_default().push(r);
    }
    let mut sizes = BTreeMap::new();
    for (date, new) in by_day {
        let path = reader::path_of(&root, date);
        let day = reader::read_day(&path, date)?;
        let unreadable = day.unreadable_lines;
        let mut merged: BTreeMap<String, Record> = day.records.into_iter().map(|r| (r.key.clone(), r)).collect();
        for r in new {
            merged.insert(r.key.clone(), r);
        }
        let mut rs: Vec<Record> = merged.into_values().collect();
        rs.sort_by(|a, b| a.t.cmp(&b.t).then_with(|| a.key.cmp(&b.key)));
        crate::writer::private_dir(path.parent().unwrap())?;
        let tmp = path.with_extension("jsonl.tmp");
        let mut bytes = 0u64;
        {
            let mut f = std::io::BufWriter::new(crate::writer::private_file(&tmp)?);
            for r in &rs {
                let mut line = serde_json::to_vec(r)?;
                line.push(b'\n');
                bytes += line.len() as u64;
                f.write_all(&line)?;
            }
            // Lines that did not parse are carried over byte for byte, after the records.
            for raw in &unreadable {
                f.write_all(raw)?;
                f.write_all(b"\n")?;
                bytes += raw.len() as u64 + 1;
            }
            let f = f.into_inner().map_err(|e| e.into_error())?;
            crate::writer::full_sync(&f)?;
        }
        std::fs::rename(&tmp, &path)?;
        sizes.insert(date, bytes);
    }
    Ok(sizes)
}

/// A lab drill's thread: "lab" or "drill" as a word of its title (never "label", "available").
fn lab_title(title: &str) -> bool {
    title.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|w| w == "lab" || w == "drill")
}
