//! The hooks' process-wide journal (one install per test binary, so all hook checks are in this one test).
use heimdall_journal::{hook, images::NoImages, JournalRead, Kind, MemJournal, Query};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn hooks_write_on_their_own_thread_once_per_notice_and_mask_tool_secrets() {
    let mem = Arc::new(MemJournal::default());
    assert!(hook::install(mem.clone(), Arc::new(NoImages)));
    assert!(!hook::install(mem.clone(), Arc::new(NoImages)));
    // Neon S6: the outbox and the bridge recorded the same notice twice under two keys; a task result's kind was
    // judged on the bridge's hashed key.
    hook::notice("t3:th:run:done", "outbox", "Worker finished.");
    hook::notice("t3:th:run:done", "bridge", "Worker finished.");
    hook::notice("crew:Ada:reply", "bridge", "Done, boss.");
    let mut call = heimdall_journal::Record::now(Kind::ToolCall, "agent", "curl -H 'Authorization: Bearer abcDEF123456.xyz' x");
    call.data = json!({"input": {"password": "hunter22"}});
    hook::record(call);
    // Relay mode: input handed to the relay is a `sent` record and the relay threads are read now.
    hook::follow("relay-thread", "agent");
    hook::schedule().lock().unwrap().done("relay-thread", 0, Some(&Default::default()), 0);
    hook::relayed("d1", "wake", "Toby: ship it");
    // Drama 3's delivery tags (21 Nov): the spoken record reads clean, the tagged line the voice got sits in its data.
    hook::spoken_voiced("v1", "Fine. I'll rebuild it tonight.", "Fine. [sighs] I'll rebuild it <whisper>tonight</whisper>.", "en", "mac");
    hook::spoken("v2", "Plain.", "en", "phone");
    // dup1214: an explicit `speak` call's line names its call; the same words from another call name that one.
    hook::with_spoken_call("speak:gen-1:7", || hook::spoken("v3", "Plain.", "en", "mac"));
    hook::with_spoken_call("speak:gen-1:8", || hook::spoken("v4", "Plain.", "en", "mac"));
    // Bug note 2026-12-07T22-28-34: the verdict keeps every field but the decider's prompt, which the archive holds.
    let decision = json!({"outcome": "send", "choice": "send", "prompt": {"questions": {"dispatch": {}}, "transcript": "long"}, "model_output": {"a": 1}, "latency_ms": 12.5});
    hook::verdict("u-42", &decision);
    assert!(hook::flush(Duration::from_secs(5)));
    let verdict = mem.query(&Query::default()).unwrap().into_iter().find(|r| r.key == "hd:verdict:u-42").unwrap();
    assert!(verdict.data.get("prompt").is_none(), "{verdict:?}");
    assert_eq!(verdict.data["prompt_ref"], json!({"in": "archive", "utterance": "u-42", "field": "decision.prompt"}));
    let mut rest = decision.clone();
    rest.as_object_mut().unwrap().remove("prompt");
    let mut kept = verdict.data.clone();
    kept.as_object_mut().unwrap().remove("prompt_ref");
    assert_eq!(kept, rest, "every other field as it was");
    assert_eq!((verdict.text.as_str(), verdict.refs.clone()), ("send", vec![json!({"utt": "u-42"})]));
    assert!(hook::verdict_data("u", &json!({"outcome": "wait"})).get("prompt_ref").is_none(), "no prompt, no reference");
    let spoken = |key: &str| mem.query(&Query::default()).unwrap().into_iter().find(|r| r.key == key).unwrap();
    assert_eq!(spoken("hd:spoken:v1").text, "Fine. I'll rebuild it tonight.");
    assert_eq!(spoken("hd:spoken:v1").data["voiced"], "Fine. [sighs] I'll rebuild it <whisper>tonight</whisper>.");
    assert!(spoken("hd:spoken:v2").data.get("voiced").is_none());
    assert!(spoken("hd:spoken:v2").data.get("call").is_none(), "a line of no call names none");
    assert_eq!((spoken("hd:spoken:v3").data["call"].clone(), spoken("hd:spoken:v4").data["call"].clone()), (json!("speak:gen-1:7"), json!("speak:gen-1:8")));
    let all = mem.query(&Query::default()).unwrap();
    let notices: Vec<_> = all.iter().filter(|r| r.key == "hd:notice:t3:th:run:done").collect();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].kind, Kind::TaskResult);
    assert_eq!(all.iter().find(|r| r.key == "hd:notice:crew:Ada:reply").unwrap().kind, Kind::CrewReply);
    let tool = all.iter().find(|r| r.kind == Kind::ToolCall).unwrap();
    assert!(!tool.text.contains("abcDEF123456") && tool.data["input"]["password"] == "[redacted]", "{tool:?}");
    assert_eq!(all.iter().find(|r| r.key == "hd:sent:d1").unwrap().data["to"], "relay");
    assert_eq!(hook::schedule().lock().unwrap().due(1).len(), 1);
}
