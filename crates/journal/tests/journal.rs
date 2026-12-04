use base64::{engine::general_purpose::STANDARD, Engine};
use heimdall_journal::capture::{Capture, Cursors, Schedule, ThreadReader};
use heimdall_journal::images::{self, DirImages, NoImages};
use heimdall_journal::{reader, salvage, Journal, JournalRead, JournalWrite, JournalWriter, Kind, MemJournal, Query, Record, SyncPolicy};
use serde_json::{json, Value};
use std::io::Write;
use std::sync::{Arc, Mutex};

const DAY: u64 = 86_400_000;
/// 2026-11-18 12:00 UTC: mid-day in every time zone from UTC-11 to UTC+11, so "+1 day" is the next local date.
const T0: u64 = 1_763_467_200_000 + 365 * DAY;

fn full_record() -> Record {
    Record {
        host_ns: Some(42),
        thread: Some("th".into()),
        run: Some("run".into()),
        pos: Some(7),
        harness: Some("claudeAgent".into()),
        account: Some("claudeAgent_2".into()),
        model: Some("claude-opus-5-5".into()),
        refs: vec![json!({"img":"ab","mime":"image/png","bytes":3})],
        ..Record::at("t3:th:item", T0, Kind::ToolResult, "tool").text("out ü\nline").data(json!({"tool":"x","output":{"a":[1,2]}}))
    }
}

#[test]
fn format_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
    let a = full_record();
    let b = Record::at("hd:x", T0 + 1, Kind::Other("checkpoint".into()), "t3");
    assert!(w.append(a.clone()).unwrap());
    assert!(w.append(b.clone()).unwrap());
    let back = Journal::open(dir.path()).query(&Query::default()).unwrap();
    assert_eq!(back, vec![a, b.clone()]);
    // Absent optional fields are left out of the line, and the kind is its name.
    let line = serde_json::to_string(&b).unwrap();
    assert_eq!(line, format!(r#"{{"v":1,"key":"hd:x","t":{},"kind":"checkpoint","actor":"t3"}}"#, T0 + 1));
    // The day file sits at journal/YYYY/MM/DD.jsonl.
    assert!(reader::day_path(&dir.path().join("journal"), T0).exists());
    for k in ["heard", "verdict", "wake", "sent", "user_message", "agent_message", "reasoning", "tool_call", "tool_result", "spoken", "shown", "notice", "task_result", "crew_reply", "harness", "compaction", "error", "made_up"] {
        assert_eq!(Kind::parse(k).as_str(), k);
    }
}

#[test]
fn crash_truncated_last_line_is_recovered() {
    let dir = tempfile::tempdir().unwrap();
    {
        let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
        for i in 0..3 {
            w.append(Record::at(format!("hd:{i}"), T0 + i, Kind::Spoken, "heimdall").text("words")).unwrap();
        }
    }
    // A power loss mid-write: half a line, no newline.
    let path = reader::day_path(&dir.path().join("journal"), T0);
    std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(br#"{"v":1,"key":"hd:torn","t":17"#).unwrap();
    let j = Journal::open(dir.path());
    let day = j.day(reader::local_date(T0)).unwrap();
    assert_eq!((day.records.len(), day.unreadable), (3, 1));
    // The next writer closes the torn line first: the new record is whole and readable.
    let w = JournalWriter::open(dir.path(), SyncPolicy::EveryAppend).unwrap();
    assert!(w.append(Record::at("hd:3", T0 + 3, Kind::Spoken, "heimdall")).unwrap());
    let day = j.day(reader::local_date(T0)).unwrap();
    assert_eq!((day.records.len(), day.unreadable), (4, 1));
    assert_eq!(day.records[3].key, "hd:3");
    // Nothing was truncated: the torn bytes are still there.
    assert!(std::fs::read_to_string(&path).unwrap().contains(r#""key":"hd:torn","t":17"#));
}

#[test]
fn duplicate_keys_are_skipped_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let r = Record::at("t3:a:1", T0, Kind::AgentMessage, "agent");
    {
        let w = JournalWriter::open(dir.path(), SyncPolicy::default()).unwrap();
        assert!(w.append(r.clone()).unwrap());
        assert!(!w.append(r.clone()).unwrap());
    }
    let w = JournalWriter::open(dir.path(), SyncPolicy::default()).unwrap();
    assert!(!w.append(r).unwrap());
    drop(w);
    assert_eq!(Journal::open(dir.path()).query(&Query::default()).unwrap().len(), 1);
}

#[test]
fn queries_by_range_thread_kind_and_tail_across_days() {
    let dir = tempfile::tempdir().unwrap();
    let w = JournalWriter::open(dir.path(), SyncPolicy::default()).unwrap();
    for d in 0..3u64 {
        for i in 0..4u64 {
            let thread = if i % 2 == 0 { "relay" } else { "crew" };
            let kind = if i == 3 { Kind::Heard } else { Kind::AgentMessage };
            // Written out of time order within the day: readers sort by time.
            w.append(Record::at(format!("k{d}{i}"), T0 + d * DAY + (3 - i) * 1000, kind, "agent").thread(thread)).unwrap();
        }
    }
    let all = w.query(&Query::default()).unwrap();
    assert_eq!(all.len(), 12);
    assert!(all.windows(2).all(|p| p[0].t <= p[1].t));
    let day1 = w.query(&Query::range(T0 + DAY - 10_000, T0 + 2 * DAY - 10_000)).unwrap();
    assert_eq!(day1.len(), 4);
    assert_eq!(w.thread_view("relay", None, None).unwrap().len(), 6);
    let tail = w.tail(&[Kind::AgentMessage], 4).unwrap();
    assert_eq!(tail.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["k10", "k22", "k21", "k20"]);
    assert!(tail.windows(2).all(|p| p[0].t <= p[1].t));
    assert_eq!(tail.last().unwrap().key, "k20");
    assert_eq!(w.since(T0 + 2 * DAY - 10_000).unwrap().len(), 4);
    // The in-memory journal answers the same way.
    let mem = MemJournal::new(all.clone());
    assert_eq!(mem.tail(&[Kind::AgentMessage], 4).unwrap(), tail);
}

fn png() -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
    b.extend(std::iter::repeat_n(7u8, 400));
    b
}

#[test]
fn images_become_refs_including_inline_data_uris() {
    let dir = tempfile::tempdir().unwrap();
    let sink = DirImages(dir.path().to_path_buf());
    let b64 = STANDARD.encode(png());
    let mut v = json!({"content":[{"type":"image","data":b64,"mimeType":"image/png"},{"type":"text","text":"ok"}],
        "anthropic":{"type":"image","source":{"type":"base64","media_type":"image/png","data":b64}},
        "bare": b64, "uri": format!("data:image/png;base64,{b64}")});
    let refs = images::strip(&mut v, &sink).unwrap();
    assert_eq!(refs.len(), 4);
    assert!(!v.to_string().contains(&b64[..40]));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    // Bug found by the salvage of real copies (20 Nov): a data URI inside a longer text (a tool result's JSON as
    // text) stayed in the line.
    let mut r = Record::at("k", T0, Kind::ToolResult, "tool").text(format!("{{\"shot\":\"data:image/png;base64,{b64}\"}} tail"));
    r.data = json!({"output": format!("before data:image/png;base64,{b64} after")});
    images::strip_record(&mut r, &sink).unwrap();
    assert!(!r.text.contains(&b64[..40]) && !r.data.to_string().contains(&b64[..40]));
    assert!(r.text.ends_with("\"} tail") && r.text.contains("[image "));
    assert_eq!(r.refs.len(), 1);
}

/// A fake T3 serving the activity view as live T3 does (checked against T3 Code, 20 Nov): pages after a position
/// (`afterPosition: -1` from the start), the newest page when no position is given, `maxCharsPerItem` up to 20 000, a
/// fixed text cut with continuation, and (when set) the app client's transport bound on a page's bytes.
struct FakeT3 {
    items: Mutex<Vec<Value>>,
    thread: Mutex<Value>,
    cut: usize,
    reads: Mutex<usize>,
    runs: Value,
    max_bytes: Option<usize>,
}

fn fake(items: Vec<Value>, thread: Value, cut: usize) -> FakeT3 {
    FakeT3 { items: Mutex::new(items), thread: Mutex::new(thread), cut, reads: Mutex::new(0), runs: json!([{"runId":"r1","model":"claude-opus-5-5","executedModel":"claude-opus-5-5"}]), max_bytes: None }
}

impl FakeT3 {
    fn item(pos: u64, typ: &str, status: &str, text: &str) -> Value {
        json!({"position":pos,"itemId":format!("i{pos}"),"runId":"r1","type":typ,"status":status,"text":text,"updatedAt":"2026-11-18T12:00:00Z","createdBy":"user"})
    }
}

#[async_trait::async_trait]
impl ThreadReader for FakeT3 {
    async fn read(&self, args: Value) -> anyhow::Result<Value> {
        *self.reads.lock().unwrap() += 1;
        let items = self.items.lock().unwrap().clone();
        let cut = |item: &Value, from: usize| {
            let text: Vec<char> = item["text"].as_str().unwrap().chars().collect();
            let end = (from + self.cut).min(text.len());
            let mut out = item.clone();
            out["text"] = json!(text[from..end].iter().collect::<String>());
            out["textTruncated"] = json!(end < text.len());
            if end < text.len() {
                out["nextTextOffset"] = json!(end);
            }
            out
        };
        anyhow::ensure!(args["maxCharsPerItem"].as_u64().is_none_or(|m| m <= 20_000), "maxCharsPerItem: Max 20000");
        if let Some(id) = args["itemId"].as_str() {
            let item = items.iter().find(|i| i["itemId"] == id).unwrap();
            return Ok(json!({"thread": *self.thread.lock().unwrap(), "items":[cut(item, args["textOffset"].as_u64().unwrap() as usize)]}));
        }
        let limit = args["limit"].as_u64().unwrap() as usize;
        let (page, has_more): (Vec<Value>, bool) = match args["afterPosition"].as_i64() {
            Some(after) => {
                let rest: Vec<&Value> = items.iter().filter(|i| i["position"].as_i64().unwrap() > after).collect();
                (rest.iter().take(limit).map(|i| cut(i, 0)).collect(), rest.len() > limit)
            }
            // Newest first: the last `limit` items, and nothing "more" after them.
            None => (items.iter().skip(items.len().saturating_sub(limit)).map(|i| cut(i, 0)).collect(), false),
        };
        let out = json!({"thread": *self.thread.lock().unwrap(), "recentRuns": self.runs, "items": page, "hasMore": has_more, "nextPosition": page.last().map(|i| i["position"].clone())});
        if let Some(max) = self.max_bytes {
            anyhow::ensure!(out.to_string().len() <= max, "T3 result exceeds transport bound; use smaller pages");
        }
        Ok(out)
    }
}

#[tokio::test(flavor = "current_thread")]
async fn capture_pages_finished_items_once() {
    let dir = tempfile::tempdir().unwrap();
    let w = JournalWriter::open(dir.path(), SyncPolicy::default()).unwrap();
    let cursors = || Cursors::open(dir.path().join("journal/cursors.json")).unwrap();
    let cap = Capture::new(w.clone(), Arc::new(NoImages), cursors());
    let mut items: Vec<Value> = (1..=250).map(|p| FakeT3::item(p, "assistant_message", "completed", &format!("reply number {p} with some words"))).collect();
    let b64 = STANDARD.encode(png());
    let tool = json!({"toolName":"mcp__heimdall__look","input":{"what":"screen"},"output":[{"type":"text","text":"seen"},{"type":"image","data":b64,"mimeType":"image/png"}]});
    items[9] = json!({"position":10,"itemId":"i10","runId":"r1","type":"dynamic_tool","status":"completed","text":serde_json::to_string_pretty(&tool).unwrap(),"updatedAt":"2026-11-18T12:00:00Z"});
    items[10] = FakeT3::item(11, "command_execution", "failed", "$ ls -la\ntotal 0");
    items[11] = FakeT3::item(12, "reasoning", "completed", "");
    items.push(FakeT3::item(251, "reasoning", "running", "thinking so f"));
    let t3 = fake(items, json!({"providerInstanceId":"claudeAgent","status":"running","activeRunId":"r1","latestRunId":"r1"}), 7);

    let p = cap.pass(&t3, "relay", "agent").await.unwrap();
    assert!(p.waiting && p.active && !p.more);
    assert_eq!(p.items, 250);
    assert_eq!(p.written, 252); // two items gave a call and a result
    assert_eq!(cap.cursor("relay").pos, Some(250));
    let recs = w.thread_view("relay", None, None).unwrap();
    // Text cut at 7 characters was joined whole.
    assert!(recs.iter().any(|r| r.text == "reply number 200 with some words"));
    let call = recs.iter().find(|r| r.key == "t3:relay:i10:call").unwrap();
    assert_eq!((call.kind.clone(), call.data["tool"].as_str()), (Kind::ToolCall, Some("mcp__heimdall__look")));
    let result = recs.iter().find(|r| r.key == "t3:relay:i10:result").unwrap();
    assert_eq!(result.refs.len(), 1);
    assert!(!serde_json::to_string(result).unwrap().contains(&b64[..40]));
    let shell = recs.iter().find(|r| r.key == "t3:relay:i11:result").unwrap();
    assert_eq!((shell.text.as_str(), shell.data["is_error"].as_bool()), ("total 0", Some(true)));
    let opaque = recs.iter().find(|r| r.key == "t3:relay:i12").unwrap();
    assert_eq!(opaque.data["opaque"], true);
    assert_eq!((opaque.harness.as_deref(), opaque.model.as_deref()), (Some("claudeAgent"), Some("claude-opus-5-5")));
    assert!(!recs.iter().any(|r| r.key == "t3:relay:i251"), "a running item is never written");

    // The run ends; the thread moves to the second account: one more item and a harness record.
    {
        let mut items = t3.items.lock().unwrap();
        items[250] = FakeT3::item(251, "reasoning", "completed", "thinking so far, done");
        items.push(FakeT3::item(252, "assistant_message", "completed", "the end"));
        *t3.thread.lock().unwrap() = json!({"providerInstanceId":"claudeAgent_2","status":"idle","latestRunId":"r1"});
    }
    let p = cap.pass(&t3, "relay", "agent").await.unwrap();
    assert_eq!((p.items, p.written, p.active, p.waiting), (2, 2, false, false));
    let recs = w.thread_view("relay", None, None).unwrap();
    assert_eq!(recs.iter().find(|r| r.key == "t3:relay:i251").unwrap().text, "thinking so far, done");
    let switch: Vec<&Record> = recs.iter().filter(|r| r.kind == Kind::Harness).collect();
    assert_eq!(switch.len(), 1);
    // Stamped at the first item of the new account, not when the pass noticed it.
    assert_eq!(switch[0].t, recs.iter().find(|r| r.key == "t3:relay:i251").unwrap().t);
    // Bug found by this test (20 Nov): a move to the second account on the same harness was not a switch.
    assert_eq!((switch[0].data["from"]["account"].as_str(), switch[0].data["to"]["harness"].as_str()), (Some("claudeAgent"), Some("claudeAgent")));
    assert_eq!(switch[0].account.as_deref(), Some("claudeAgent_2"));

    // A crash between the append and the cursor save: the cursor is behind; the next pass writes nothing twice.
    drop(cap);
    std::fs::write(dir.path().join("journal/cursors.json"), r#"{"relay":{"pos":100,"harness":"claudeAgent","account":"claudeAgent_2","model":"claude-opus-5-5"}}"#).unwrap();
    let cap = Capture::new(w.clone(), Arc::new(NoImages), cursors());
    let before = w.query(&Query::default()).unwrap().len();
    let p = cap.pass(&t3, "relay", "agent").await.unwrap();
    assert_eq!((p.items, p.written), (152, 0));
    assert_eq!(w.query(&Query::default()).unwrap().len(), before + 0);
}

#[test]
fn schedule_reads_on_events_and_every_5s_while_active() {
    let mut s = Schedule::default();
    s.follow("relay", "agent");
    s.follow("c1", "crew:Ada");
    assert_eq!(s.due(0).len(), 2);
    let idle = heimdall_journal::capture::Pass::default();
    s.done("relay", 0, Some(&idle), 0);
    s.done("c1", 0, Some(&idle), 0);
    assert!(s.due(1_000).is_empty());
    s.sent("relay");
    assert_eq!(s.due(1_000), vec![("relay".to_string(), "agent".to_string())]);
    let active = heimdall_journal::capture::Pass { active: true, ..Default::default() };
    let ticket = s.ticket("relay");
    s.done("relay", ticket, Some(&active), 1_000);
    assert!(s.due(5_999).is_empty());
    assert_eq!(s.due(6_000).len(), 1);
    s.run_ended("c1");
    assert_eq!(s.due(2_000).len(), 1);
    // Idle threads are read once a minute.
    let ticket = s.ticket("c1");
    s.done("c1", ticket, Some(&idle), 2_000);
    assert!(!s.due(61_999).iter().any(|(t, _)| t == "c1"));
    assert!(s.due(62_000).iter().any(|(t, _)| t == "c1"));
}

fn pi_line(v: Value) -> String {
    serde_json::to_string(&v).unwrap() + "\n"
}

#[test]
fn salvage_of_a_synthetic_pi_session_maps_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let b64 = STANDARD.encode(png());
    let ts = "2026-11-18T12:00:00.000Z";
    let mut s = String::new();
    s += &pi_line(json!({"type":"session","id":"s","timestamp":ts,"cwd":"/x","version":3}));
    s += &pi_line(json!({"type":"model_change","id":"m","parentId":"s","timestamp":ts,"provider":"openai","modelId":"gpt-x"}));
    s += &pi_line(json!({"type":"message","id":"u1","parentId":"m","timestamp":ts,"message":{"role":"user","timestamp":1,"content":[
        {"type":"text","text":"[Heimdall delivery: d1]\n[Now: Wednesday 18 Nov 2026, 13:00]\nTranscript:\n[11:59:30 Mic · User] Ship it.\n[11:59:40 Mic · Ada] Sure.\nOwner's wake instruction:\nAct on it."},
        {"type":"image","data":b64,"mimeType":"image/png"}]}}));
    s += &pi_line(json!({"type":"message","id":"a1","parentId":"u1","timestamp":ts,"message":{"role":"assistant","model":"gpt-x","provider":"openai","content":[
        {"type":"thinking","thinking":"","thinkingSignature":"enc"},{"type":"text","text":"On it.","textSignature":"x"},
        {"type":"toolCall","id":"c1","name":"look","arguments":{"what":"screen"}}]}}));
    s += &pi_line(json!({"type":"message","id":"r1","parentId":"a1","timestamp":ts,"message":{"role":"toolResult","toolCallId":"c1","toolName":"look","isError":false,"durationMs":5,
        "content":[{"type":"text","text":"seen"},{"type":"image","data":b64,"mimeType":"image/png"}]}}));
    s += &pi_line(json!({"type":"custom_message","id":"n1","parentId":"r1","timestamp":ts,"customType":"heimdall_context","display":true,"content":"[Heimdall notice: task-done]\nfinished"}));
    s += &pi_line(json!({"type":"custom_message","id":"n2","parentId":"n1","timestamp":ts,"customType":"heimdall_context","display":true,"content":"[Relayed: this reached the relay agent.] Transcript:\n[11:59:30 Mic · User] Ship it."}));
    s += &pi_line(json!({"type":"custom","id":"e1","parentId":"n2","timestamp":ts,"customType":"heimdall_effects","data":{"n":1}}));
    s += &pi_line(json!({"type":"compaction","id":"k1","parentId":"e1","timestamp":ts,"summary":"so far","tokensBefore":10,"firstKeptEntryId":"u1"}));
    s += "{\"type\":\"message\",\"id\":\"torn";
    let pi = dir.path().join("pi.jsonl");
    std::fs::write(&pi, s).unwrap();
    let out = dir.path().join("out");
    let run = || {
        let mut report = salvage::Report::default();
        let recs = salvage::pi_session(&pi, &DirImages(out.join("images")), &mut report).unwrap();
        (recs, report)
    };
    let (recs, report) = run();
    assert_eq!(report.unreadable, 1);
    let kinds = |k: Kind| recs.iter().filter(|r| r.kind == k).count();
    assert_eq!(kinds(Kind::Sent), 1);
    assert_eq!(kinds(Kind::Wake), 1);
    assert_eq!(kinds(Kind::Heard), 3); // the relayed copy of the user's line is the same record key
    assert_eq!(recs.iter().filter(|r| r.kind == Kind::Heard).map(|r| r.key.clone()).collect::<std::collections::HashSet<_>>().len(), 2);
    assert_eq!((kinds(Kind::Reasoning), kinds(Kind::AgentMessage), kinds(Kind::ToolCall), kinds(Kind::ToolResult)), (1, 1, 1, 1));
    assert_eq!((kinds(Kind::Notice), kinds(Kind::Compaction), kinds(Kind::Harness)), (1, 1, 1));
    assert_eq!(recs.iter().find(|r| r.kind == Kind::Reasoning).unwrap().data["opaque"], true);
    let result = recs.iter().find(|r| r.kind == Kind::ToolResult).unwrap();
    assert_eq!((result.key.as_str(), result.refs.len(), result.text.as_str()), ("pi:c1:result", 1, "seen"));
    let heard = recs.iter().find(|r| r.kind == Kind::Heard && r.actor == "owner").unwrap();
    assert_eq!(heard.text, "Ship it.");
    assert_eq!(report.unmapped.get("pi:context.relayed"), Some(&1));
    assert!(!recs.iter().any(|r| serde_json::to_string(r).unwrap().contains(&b64[..40])));

    salvage::write(&out, recs).unwrap();
    let snapshot = |p: &std::path::Path| {
        let mut v: Vec<(String, Vec<u8>)> = walk(p).into_iter().map(|f| (f.display().to_string(), std::fs::read(&f).unwrap())).collect();
        v.sort();
        v
    };
    let first = snapshot(&out);
    let (recs, _) = run();
    salvage::write(&out, recs).unwrap();
    assert_eq!(first, snapshot(&out), "a second salvage leaves every file unchanged");
    let back = Journal::open(&out).query(&Query::default()).unwrap();
    assert_eq!(back.len(), 14); // 15 records, the heard line carried twice is one
}

#[test]
fn salvage_of_a_synthetic_t3_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t3.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE orchestration_v2_projection_threads (thread_id, title, payload_json);
         CREATE TABLE orchestration_v2_projection_runs (run_id, thread_id, ordinal, provider_instance_id, payload_json, requested_at);
         CREATE TABLE orchestration_v2_projection_turn_items (turn_item_id, thread_id, type, status, payload_json, ordinal);
         CREATE TABLE orchestration_v2_turn_item_positions (thread_id, turn_item_id, ordinal);",
    )
    .unwrap();
    db.execute("INSERT INTO orchestration_v2_projection_threads VALUES('t1','Heimdall relay lab drill','{}')", []).unwrap();
    for (run, ord, inst) in [("r1", 1, "claudeAgent"), ("r2", 2, "claudeAgent_2")] {
        db.execute("INSERT INTO orchestration_v2_projection_runs VALUES(?1,'t1',?2,?3,?4,'2026-11-18T12:00:00Z')", rusqlite::params![run, ord, inst, json!({"modelSelection":{"instanceId":inst,"model":"m"}}).to_string()]).unwrap();
    }
    let items = [
        ("i1", "user_message", json!({"runId":"r1","createdBy":"agent","creationSource":"mcp","text":"hello","attachments":[],"completedAt":"2026-11-18T12:00:01Z"})),
        ("i2", "command_execution", json!({"runId":"r1","input":"ls","output":"x","exitCode":2,"startedAt":"2026-11-18T12:00:02Z","completedAt":"2026-11-18T12:00:03Z","nativeItemRef":{"driver":"d"}})),
        ("i3", "checkpoint", json!({"runId":"r2","files":["a"],"checkpointId":"c","completedAt":"2026-11-18T12:00:04Z"})),
        ("i4", "reasoning", json!({"runId":"r2","text":"why","completedAt":"2026-11-18T12:00:05Z"})),
    ];
    for (i, (id, typ, p)) in items.iter().enumerate() {
        db.execute("INSERT INTO orchestration_v2_projection_turn_items VALUES(?1,'t1',?2,'completed',?3,?4)", rusqlite::params![id, typ, p.to_string(), i as i64]).unwrap();
        db.execute("INSERT INTO orchestration_v2_turn_item_positions VALUES('t1',?1,?2)", rusqlite::params![id, i as i64 + 1]).unwrap();
    }
    drop(db);
    let mut report = salvage::Report::default();
    let recs = salvage::t3_db(&path, &["t1".into(), "gone".into()], &NoImages, &mut report).unwrap();
    let keys: Vec<&str> = recs.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["t3:t1:harness:r2", "t3:t1:i1", "t3:t1:i2:call", "t3:t1:i2:result", "t3:t1:i3", "t3:t1:i4"]);
    let result = &recs[3];
    assert_eq!((result.data["exit_code"].as_i64(), result.data["t3"]["started"].as_u64().is_some(), result.data["t3"]["lab"].as_bool()), (Some(2), true, Some(true)));
    assert_eq!(recs[1].actor, "heimdall");
    assert_eq!(recs[5].account.as_deref(), Some("claudeAgent_2"));
    assert_eq!(recs[5].pos, Some(4));
    assert_eq!(report.unmapped.get("t3:checkpoint"), Some(&1));
    assert_eq!(report.unmapped.get("t3:thread not found"), Some(&1));
}

fn walk(p: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(p).unwrap().flatten() {
        if e.file_type().unwrap().is_dir() {
            out.extend(walk(&e.path()));
        } else {
            out.push(e.path());
        }
    }
    out
}

// ---- Fixes after the round-1 reviews (20 Nov; findings in lab/reviewer-comparison-2026-11-20/round-1-store) ----

fn writer() -> (tempfile::TempDir, Arc<JournalWriter>) {
    let dir = tempfile::tempdir().unwrap();
    let w = JournalWriter::open(dir.path(), SyncPolicy::default()).unwrap();
    (dir, w)
}

fn capture(dir: &std::path::Path, w: &Arc<JournalWriter>, sink: Arc<dyn images::ImageSink>) -> Capture {
    Capture::new(w.clone(), sink, Cursors::open(dir.join("journal/cursors.json")).unwrap())
}

const IDLE: &str = r#"{"providerInstanceId":"claudeAgent","status":"idle","latestRunId":"r1"}"#;

/// Bug (neon B3): a thread never read was read without a position, which T3 answers with its newest page, so every
/// earlier item of an existing relay thread was skipped. Live T3's first item is position 0.
#[tokio::test(flavor = "current_thread")]
async fn a_thread_never_read_is_read_from_its_first_item() {
    let (dir, w) = writer();
    let cap = capture(dir.path(), &w, Arc::new(NoImages));
    let items: Vec<Value> = (0..130).map(|p| FakeT3::item(p, "assistant_message", "completed", &format!("line {p}"))).collect();
    let t3 = fake(items, serde_json::from_str(IDLE).unwrap(), 1000);
    let p = cap.pass(&t3, "relay", "agent").await.unwrap();
    assert_eq!(p.items, 130);
    assert!(w.thread_view("relay", None, None).unwrap().iter().any(|r| r.key == "t3:relay:i0"));
}

/// Bug (neon B3): a page bigger than the app's T3 transport bound failed every pass (and dropped the shared T3
/// connection); it is read again with fewer items.
#[tokio::test(flavor = "current_thread")]
async fn a_page_over_the_transport_bound_is_read_again_smaller() {
    let (dir, w) = writer();
    let cap = capture(dir.path(), &w, Arc::new(NoImages));
    let big = "x".repeat(9_000);
    let items: Vec<Value> = (0..12).map(|p| FakeT3::item(p, "assistant_message", "completed", &big)).collect();
    let mut t3 = fake(items, serde_json::from_str(IDLE).unwrap(), 20_000);
    t3.max_bytes = Some(40_000);
    let p = cap.pass(&t3, "relay", "agent").await.unwrap();
    assert_eq!((p.items, cap.cursor("relay").pos), (12, Some(11)));
}

/// An image sink like the archive's: PNG, JPEG and WebP only.
struct ArchiveLike(std::path::PathBuf);
impl images::ImageSink for ArchiveLike {
    fn put(&self, bytes: &[u8], mime: &str) -> anyhow::Result<images::Stored> {
        anyhow::ensure!(images::STORE_TYPES.contains(&mime), "unsupported archived image {mime}");
        images::DirImages(self.0.clone()).put(bytes, mime)
    }
}

fn gif() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
        enc.encode(&[255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 9, 9, 9, 255], 2, 2, image::ExtendedColorType::Rgba8).unwrap();
    }
    out
}

/// Bug (neon B2, sol B4, opus B1): an image the archive refuses (a GIF, an SVG data URI, a `image/jpg` label) failed
/// the item, the cursor never moved and the thread was stuck for good. Now a GIF becomes a PNG in the store, an SVG
/// stays as a journal side file, and the cursor moves on.
#[tokio::test(flavor = "current_thread")]
async fn an_image_the_archive_refuses_never_stops_capture() {
    let (dir, w) = writer();
    let store = dir.path().join("store");
    let side = dir.path().join("journal/images");
    let sink: Arc<dyn images::ImageSink> = Arc::new(images::Layered { store: Arc::new(ArchiveLike(store.clone())), side: DirImages(side.clone()) });
    let cap = capture(dir.path(), &w, sink);
    let svg = STANDARD.encode(br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#);
    let jpg = STANDARD.encode([0xff, 0xd8, 0xff, 0xe0, 1, 2, 3, 4]);
    let tool = json!({"toolName":"Read","input":{"file":"page.html"},"output":[
        {"type":"image","data":STANDARD.encode(gif()),"mimeType":"image/gif"},
        {"type":"image","data":jpg,"mimeType":"image/jpg"},
        {"type":"text","text":format!("<img src=\"data:image/svg+xml;base64,{svg}\">")}]});
    let items = vec![
        json!({"position":0,"itemId":"i0","runId":"r1","type":"dynamic_tool","status":"completed","text":serde_json::to_string_pretty(&tool).unwrap(),"updatedAt":"2026-11-18T12:00:00Z"}),
        FakeT3::item(1, "assistant_message", "completed", "after the images"),
    ];
    let t3 = fake(items, serde_json::from_str(IDLE).unwrap(), 100_000);
    let p = cap.pass(&t3, "relay", "agent").await.unwrap();
    assert_eq!((p.items, cap.cursor("relay").pos), (2, Some(1)));
    let recs = w.thread_view("relay", None, None).unwrap();
    let result = recs.iter().find(|r| r.key == "t3:relay:i0:result").unwrap();
    let line = serde_json::to_string(result).unwrap();
    assert!(!line.contains(&svg[..20]) && !line.contains("R0lGOD"), "{line}");
    let by = |m: &str| result.refs.iter().find(|r| r["mime"] == m || r["from"] == m).cloned().unwrap();
    assert_eq!((by("image/gif")["mime"].as_str(), by("image/gif")["in"].as_str()), (Some("image/png"), None));
    assert_eq!(by("image/jpeg")["mime"], "image/jpeg");
    assert_eq!(by("image/svg+xml")["in"], "journal");
    assert!(side.join(format!("{}.svg", by("image/svg+xml")["img"].as_str().unwrap())).exists());
    assert_eq!(std::fs::read_dir(&store).unwrap().count(), 2);
}

/// Bug (neon B5, opus S2): an item T3 left `running` by a run that is over stalled the thread for good. Opus S1: an
/// unknown status was written as finished. Now only the active run's unfinished items wait.
#[tokio::test(flavor = "current_thread")]
async fn only_the_active_runs_unfinished_items_wait() {
    let (dir, w) = writer();
    let cap = capture(dir.path(), &w, Arc::new(NoImages));
    let mut stale = FakeT3::item(0, "reasoning", "running", "an old run's thought");
    stale["runId"] = json!("r0");
    let mut fresh = FakeT3::item(1, "dynamic_tool", "awaiting_approval", "{}");
    fresh["runId"] = json!("r1");
    let t3 = fake(vec![stale, fresh], json!({"providerInstanceId":"claudeAgent","status":"running","activeRunId":"r1","latestRunId":"r1"}), 1000);
    let p = cap.pass(&t3, "relay", "agent").await.unwrap();
    assert!(p.waiting);
    assert_eq!((p.items, cap.cursor("relay").pos), (1, Some(0)));
    assert_eq!(w.thread_view("relay", None, None).unwrap()[0].data["t3"]["status"], "running");
    // The run ends without the item reaching a status T3 calls terminal: written as it is.
    *t3.thread.lock().unwrap() = serde_json::from_str(IDLE).unwrap();
    let p = cap.pass(&t3, "relay", "agent").await.unwrap();
    assert_eq!((p.items, p.waiting), (1, false));
}

/// Bug (sol S1, opus N7): a continuation that came back empty, for another item or past the cap was taken as whole.
#[tokio::test(flavor = "current_thread")]
async fn an_incomplete_continuation_is_marked() {
    struct Broken;
    #[async_trait::async_trait]
    impl ThreadReader for Broken {
        async fn read(&self, args: Value) -> anyhow::Result<Value> {
            if args["itemId"].is_string() {
                return Ok(json!({"items":[{"itemId":"other","text":"zzz","textTruncated":false}]}));
            }
            Ok(json!({"thread": serde_json::from_str::<Value>(IDLE).unwrap(), "items":[{"position":0,"itemId":"i0","runId":"r1","type":"assistant_message","status":"completed","text":"half","textTruncated":true,"nextTextOffset":4}],"hasMore":false}))
        }
    }
    let (dir, w) = writer();
    let cap = capture(dir.path(), &w, Arc::new(NoImages));
    cap.pass(&Broken, "relay", "agent").await.unwrap();
    let r = &w.thread_view("relay", None, None).unwrap()[0];
    assert_eq!((r.text.as_str(), r.data["t3"]["text_incomplete"].as_bool()), ("half", Some(true)));
}

/// A page that moves nothing while T3 says there is more ends the pass (neon B3): never 50 reads of one page.
#[tokio::test(flavor = "current_thread")]
async fn a_page_that_moves_nothing_ends_the_pass() {
    struct Stuck(Mutex<usize>);
    #[async_trait::async_trait]
    impl ThreadReader for Stuck {
        async fn read(&self, _: Value) -> anyhow::Result<Value> {
            *self.0.lock().unwrap() += 1;
            Ok(json!({"thread": serde_json::from_str::<Value>(IDLE).unwrap(), "items":[{"itemId":"x","type":"assistant_message","status":"completed"}],"hasMore":true}))
        }
    }
    let (dir, w) = writer();
    let cap = capture(dir.path(), &w, Arc::new(NoImages));
    let t3 = Stuck(Mutex::new(0));
    let p = cap.pass(&t3, "relay", "agent").await.unwrap();
    assert!(!p.more);
    assert_eq!(*t3.0.lock().unwrap(), 1);
}

/// Bug (neon N15, sol S3): a backlog read after a switch was stamped with the thread's present harness and account.
/// Each item now carries its own run's, and the change between runs is a `harness` record.
#[tokio::test(flavor = "current_thread")]
async fn each_item_carries_its_own_runs_harness() {
    let (dir, w) = writer();
    let cap = capture(dir.path(), &w, Arc::new(NoImages));
    let mut a = FakeT3::item(0, "assistant_message", "completed", "from claude");
    a["runId"] = json!("r1");
    let mut b = FakeT3::item(1, "assistant_message", "completed", "from codex");
    b["runId"] = json!("r2");
    let mut t3 = fake(vec![a, b], json!({"providerInstanceId":"codex","status":"idle","latestRunId":"r2"}), 1000);
    t3.runs = json!([{"runId":"r1","providerInstanceId":"claudeAgent","model":"claude-opus-5-5"},{"runId":"r2","providerInstanceId":"codex","model":"gpt-6.2-sol"}]);
    cap.pass(&t3, "relay", "agent").await.unwrap();
    let recs = w.thread_view("relay", None, None).unwrap();
    let get = |k: &str| recs.iter().find(|r| r.key == k).unwrap();
    assert_eq!((get("t3:relay:i0").harness.as_deref(), get("t3:relay:i0").model.as_deref()), (Some("claudeAgent"), Some("claude-opus-5-5")));
    assert_eq!((get("t3:relay:i1").harness.as_deref(), get("t3:relay:i1").model.as_deref()), (Some("codex"), Some("gpt-6.2-sol")));
    let switch: Vec<&Record> = recs.iter().filter(|r| r.kind == Kind::Harness).collect();
    assert_eq!(switch.len(), 1);
    assert_eq!((switch[0].data["from"]["harness"].as_str(), switch[0].data["to"]["harness"].as_str(), switch[0].run.as_deref()), (Some("claudeAgent"), Some("codex"), Some("r2")));
}

/// Secrets in tool inputs and outputs are masked with the tool log's redaction (integrator, 20 Nov; opus S5).
#[tokio::test(flavor = "current_thread")]
async fn secrets_in_tool_records_are_masked() {
    let (dir, w) = writer();
    let cap = capture(dir.path(), &w, Arc::new(NoImages));
    let pem = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmU=\n-----END OPENSSH PRIVATE KEY-----";
    let tool = json!({"toolName":"Bash","input":{"command":"curl -H 'Authorization: Bearer abcDEF123456.xyz' x","api_key":"Zx9Zx9Zx9Zx9"},"output":format!("OPENAI_API_KEY=sk-proj-AbC123dEf456\n{pem}")});
    let items = vec![
        json!({"position":0,"itemId":"i0","runId":"r1","type":"dynamic_tool","status":"completed","text":serde_json::to_string_pretty(&tool).unwrap(),"updatedAt":"2026-11-18T12:00:00Z"}),
        FakeT3::item(1, "command_execution", "completed", "$ export GITHUB_TOKEN=ghp_0123456789abcdef\nok"),
    ];
    let t3 = fake(items, serde_json::from_str(IDLE).unwrap(), 100_000);
    cap.pass(&t3, "relay", "agent").await.unwrap();
    let all = serde_json::to_string(&w.thread_view("relay", None, None).unwrap()).unwrap();
    for secret in ["abcDEF123456", "Zx9Zx9Zx9Zx9", "AbC123dEf456", "b3BlbnNzaC1rZXktdjEAAAAABG5vbmU", "ghp_0123456789abcdef"] {
        assert!(!all.contains(secret), "{secret} in {all}");
    }
    assert!(all.contains("Bearer [redacted]") && all.contains("PRIVATE KEY-----[redacted]-----END"), "{all}");
}

/// Integration review 21 Nov (F17): a message into a crewmate's thread keeps the crewmate's actor (the sender is kept
/// beside it), so the relay's conversation readers leave it out.
#[tokio::test(flavor = "current_thread")]
async fn a_message_into_a_crew_thread_keeps_the_crewmates_actor() {
    let (dir, w) = writer();
    let cap = capture(dir.path(), &w, Arc::new(NoImages));
    let mut brief = FakeT3::item(0, "user_message", "completed", "Your brief: watch the build.");
    brief["createdBy"] = json!("agent");
    let typed = FakeT3::item(1, "user_message", "completed", "and the tests");
    let t3 = fake(vec![brief, typed], serde_json::from_str(IDLE).unwrap(), 100);
    cap.pass(&t3, "c1", "crew:Ada").await.unwrap();
    let recs = w.thread_view("c1", None, None).unwrap();
    let users: Vec<(&str, &str)> = recs.iter().filter(|r| r.kind == Kind::UserMessage).map(|r| (r.actor.as_str(), r.data["from"].as_str().unwrap_or(""))).collect();
    assert_eq!(users, vec![("crew:Ada", "heimdall"), ("crew:Ada", "owner")]);
    // The relay's own thread still names who wrote.
    let mut relayed = FakeT3::item(0, "user_message", "completed", "[For Heimdall, a notice] x");
    relayed["createdBy"] = json!("agent");
    let t3 = fake(vec![relayed], serde_json::from_str(IDLE).unwrap(), 100);
    cap.pass(&t3, "relay", "agent").await.unwrap();
    assert_eq!(w.thread_view("relay", None, None).unwrap().iter().find(|r| r.kind == Kind::UserMessage).map(|r| r.actor.clone()).as_deref(), Some("heimdall"));
}

/// Integration review 21 Nov (F20): an archived relay read to the end is not read again each time discovery lists it.
#[test]
fn a_retired_thread_read_to_the_end_stays_dropped_until_followed_again() {
    let idle = heimdall_journal::capture::Pass::default();
    let mut s = Schedule::default();
    s.retire("old-relay", "agent");
    assert_eq!(s.due(0).len(), 1, "read once to catch up");
    let t = s.ticket("old-relay");
    s.done("old-relay", t, Some(&idle), 0);
    assert!(s.followed().is_empty());
    s.retire("old-relay", "agent"); // the next discovery pass lists it again
    assert!(s.followed().is_empty() && s.due(120_000).is_empty(), "never read again");
    s.follow("old-relay", "agent"); // unarchived
    assert_eq!(s.due(120_000).len(), 1);
}

/// Sol B3: the cursor is saved only after the records it covers were flushed to the device.
#[tokio::test(flavor = "current_thread")]
async fn the_cursor_is_saved_after_a_flush() {
    struct Counting(Arc<JournalWriter>, Mutex<usize>);
    impl JournalWrite for Counting {
        fn append(&self, r: Record) -> anyhow::Result<bool> {
            self.0.append(r)
        }
        fn sync(&self) -> anyhow::Result<()> {
            *self.1.lock().unwrap() += 1;
            self.0.sync()
        }
    }
    let (dir, w) = writer();
    let j = Arc::new(Counting(w.clone(), Mutex::new(0)));
    let cap = Capture::new(j.clone(), Arc::new(NoImages), Cursors::open(dir.path().join("journal/cursors.json")).unwrap());
    let t3 = fake(vec![FakeT3::item(0, "assistant_message", "completed", "x")], serde_json::from_str(IDLE).unwrap(), 100);
    cap.pass(&t3, "relay", "agent").await.unwrap();
    assert!(*j.1.lock().unwrap() >= 1);
    assert!(std::fs::read_to_string(dir.path().join("journal/cursors.json")).unwrap().contains("\"pos\": 0"));
}

/// Neon S8: a send during a pass was forgotten when the pass ended; a failing thread was read every 5 s forever
/// (neon S8, opus N1); an archived relay stayed followed for good.
#[test]
fn schedule_keeps_mid_pass_events_backs_off_and_retires() {
    let idle = heimdall_journal::capture::Pass::default();
    let mut s = Schedule::default();
    s.follow("relay", "agent");
    let ticket = s.ticket("relay");
    s.sent("relay"); // during the pass
    s.done("relay", ticket, Some(&idle), 0);
    assert_eq!(s.due(1).len(), 1, "the send during the pass keeps it due");
    // Failures wait 5 s, then 10 s, …
    let t = s.ticket("relay");
    s.done("relay", t, None, 1_000);
    assert!(s.due(5_999).is_empty());
    assert_eq!(s.due(6_000).len(), 1);
    s.done("relay", t, None, 6_000);
    assert!(s.due(15_999).is_empty());
    assert_eq!(s.due(16_000).len(), 1);
    // Retired: read until caught up, then dropped.
    s.retire("relay", "agent");
    s.done("relay", t, Some(&heimdall_journal::capture::Pass { more: true, ..Default::default() }), 20_000);
    assert_eq!(s.followed().len(), 1);
    s.done("relay", t, Some(&idle), 20_001);
    assert!(s.followed().is_empty());
    // Input handed to the relay marks every relay thread.
    s.follow("r1", "agent");
    s.follow("c1", "crew:Ada");
    s.done("r1", 0, Some(&idle), 30_000);
    s.done("c1", 0, Some(&idle), 30_000);
    s.sent_actor("agent");
    assert_eq!(s.due(30_001), vec![("r1".to_string(), "agent".to_string())]);
}

/// Neon S11, opus N3/N4: a record in the next day's file (written in another time zone) is found by a range query;
/// `last` counts distinct records.
#[test]
fn queries_read_neighbouring_days_and_count_distinct_records() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("journal");
    let line = |r: &Record| serde_json::to_string(r).unwrap() + "\n";
    let write = |day: u64, text: String| {
        let p = reader::day_path(&root, T0 + day * DAY);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::OpenOptions::new().create(true).append(true).open(p).unwrap().write_all(text.as_bytes()).unwrap();
    };
    let a = Record::at("a", T0, Kind::AgentMessage, "agent");
    let b = Record::at("b", T0 + 1000, Kind::AgentMessage, "agent");
    write(0, line(&a));
    write(1, line(&b) + &line(&a)); // b written after a zone change; a again (a salvage merged twice)
    let j = Journal::open(dir.path());
    assert_eq!(j.query(&Query::range(T0 + 500, T0 + 2000)).unwrap().iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["b"]);
    assert_eq!(j.query(&Query::default().last(2)).unwrap().iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["a", "b"]);
}

/// Neon S10, sol S4/S5, opus S4: salvage keeps unreadable lines, refuses a live journal and writes private files.
#[test]
fn salvage_keeps_unreadable_lines_refuses_a_live_journal_and_is_private() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("journal");
    let p = reader::day_path(&root, T0);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, "{\"v\":1,\"key\":\"torn\n").unwrap();
    salvage::write(dir.path(), vec![Record::at("k", T0, Kind::AgentMessage, "agent")]).unwrap();
    let text = std::fs::read_to_string(&p).unwrap();
    assert!(text.contains("\"key\":\"k\"") && text.contains("{\"v\":1,\"key\":\"torn"), "{text}");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    let img = DirImages(dir.path().join("images"));
    let s = images::ImageSink::put(&img, &png(), "image/png").unwrap();
    assert_eq!(std::fs::metadata(dir.path().join(format!("images/{}.png", s.id))).unwrap().permissions().mode() & 0o777, 0o600);
    let _live = JournalWriter::open(dir.path(), SyncPolicy::default()).unwrap();
    assert!(salvage::write(dir.path(), vec![Record::at("k2", T0, Kind::AgentMessage, "agent")]).is_err());
}

/// Neon N13, opus N9, sol S6: salvage of a T3 database: a NULL run time, a file search kept as such, "label" is not a
/// lab, and a database error is never counted as a missing thread.
#[test]
fn salvage_of_t3_edge_cases() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t3.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE orchestration_v2_projection_threads (thread_id, title, payload_json);
         CREATE TABLE orchestration_v2_projection_runs (run_id, thread_id, ordinal, provider_instance_id, payload_json, requested_at);
         CREATE TABLE orchestration_v2_projection_turn_items (turn_item_id, thread_id, type, status, payload_json, ordinal);
         CREATE TABLE orchestration_v2_turn_item_positions (thread_id, turn_item_id, ordinal);
         INSERT INTO orchestration_v2_projection_threads VALUES('t1','Heimdall relay label work','{}');
         INSERT INTO orchestration_v2_projection_runs VALUES('r1','t1',1,'claudeAgent','{}','2026-11-18T12:00:00Z');
         INSERT INTO orchestration_v2_projection_runs VALUES('r2','t1',2,'codex','{}',NULL);",
    )
    .unwrap();
    let p = json!({"runId":"r2","pattern":"*.rs","results":["a.rs"],"createdAt":"2026-11-18T12:00:01Z"});
    db.execute("INSERT INTO orchestration_v2_projection_turn_items VALUES('i1','t1','file_search','completed',?1,1)", [p.to_string()]).unwrap();
    drop(db);
    let mut report = salvage::Report::default();
    let recs = salvage::t3_db(&path, &["t1".into()], &NoImages, &mut report).unwrap();
    let call = recs.iter().find(|r| r.key == "t3:t1:i1:call").unwrap();
    assert_eq!((call.data["tool"].as_str(), call.data["t3"]["type"].as_str(), call.data["t3"]["lab"].as_bool()), (Some("file_search"), Some("file_search"), None));
    assert!(call.t > 0, "dated by createdAt, not 1970");
    // A broken database is an error, not "thread not found".
    let bad = dir.path().join("bad.sqlite");
    rusqlite::Connection::open(&bad).unwrap().execute_batch("CREATE TABLE x(y)").unwrap();
    assert!(salvage::t3_db(&bad, &["t1".into()], &NoImages, &mut salvage::Report::default()).is_err());
}

/// ---- t3native ---- Round 3 review (sol B1): an item of a forgotten range that the capture reaches later (T3 was
/// unreachable, the thread in back-off) is not written and its screenshot is never stored again; the cursor moves on,
/// and an item outside the range is written as before.
#[tokio::test(flavor = "current_thread")]
async fn a_late_item_of_a_forgotten_range_stores_no_image() {
    struct Counting(Mutex<usize>);
    impl images::ImageSink for Counting {
        fn put(&self, bytes: &[u8], mime: &str) -> anyhow::Result<images::Stored> {
            *self.0.lock().unwrap() += 1;
            <images::NoImages as images::ImageSink>::put(&images::NoImages, bytes, mime)
        }
    }
    let (dir, w) = writer();
    let t = heimdall_journal::capture::time_ms(&json!("2026-11-18T12:00:00Z")).unwrap();
    assert_eq!(w.forget(t - 60_000, t + 60_000, false).unwrap().records, 0);
    let sink = Arc::new(Counting(Mutex::new(0)));
    let cap = capture(dir.path(), &w, sink.clone());
    let tool = json!({"toolName":"mcp__heimdall_t3__look","input":{},"output":[{"type":"image","data":STANDARD.encode(png()),"mimeType":"image/png"}]});
    let look = |pos: u64, at: &str| json!({"position":pos,"itemId":format!("i{pos}"),"runId":"r1","type":"dynamic_tool","status":"completed","text":serde_json::to_string_pretty(&tool).unwrap(),"updatedAt":at});
    let t3 = fake(vec![look(0, "2026-11-18T12:00:00Z"), look(1, "2026-11-18T13:00:00Z")], serde_json::from_str(IDLE).unwrap(), 100_000);
    let p = cap.pass(&t3, "relay", "agent").await.unwrap();
    assert_eq!(p.items, 2);
    assert_eq!(*sink.0.lock().unwrap(), 1, "only the look outside the range stored its image");
    let keys: Vec<String> = w.thread_view("relay", None, None).unwrap().into_iter().map(|r| r.key).collect();
    assert_eq!(keys, ["t3:relay:i1:call", "t3:relay:i1:result"]);
    assert_eq!(cap.cursor("relay").pos, Some(1));
}

/// Night 1203 (VM run B): alpha.2 labelled the user's lines with the name chosen in Setup; the carry counts that name
/// as the user's own, besides the internal `User`, and leaves everyone else a speaker.
#[test]
fn salvage_counts_the_name_from_setup_as_the_users_own_label() {
    let text = "Transcript:\n[11:59:30 Mic · Tester] Ship it.\n[11:59:35 Mic · User] And test it.\n[11:59:40 Mic · Ada] Sure.";
    let t = 1_795_000_000_000;
    let actors = |names: &[String]| {
        let mut out = vec![];
        salvage::with_owner_names(names, || salvage::heard_lines(text, t, &mut out));
        out.into_iter().map(|r| r.actor).collect::<Vec<_>>()
    };
    assert_eq!(actors(&["Tester".to_owned()]), ["owner", "owner", "speaker:Ada"]);
    assert_eq!(actors(&[]), ["speaker:Tester", "owner", "speaker:Ada"]);
}
