//! Suggestions on T3: the plan, Heimdall's searches, the answer. No network and no model: the calls are a scripted
//! `ask` (and, once, a scripted T3 behind the real call path), the searches a fake `Search`.
use super::*;
use crate::background_call::{Answer, Call, Usage};
use std::cell::RefCell;

const MODEL: &str = "claude-haiku-5-5";

/// Searches that answer from a table and remember what they were asked.
#[derive(Default)]
struct Fake {
    asked: RefCell<Vec<(String, String)>>,
    no_archive: bool,
}
impl Search for Fake {
    fn files(&self, words: &str) -> Result<Vec<String>> {
        self.asked.borrow_mut().push((SEARCH_FILES.into(), words.into()));
        Ok(match words.to_lowercase().as_str() {
            "cad drawing" => vec!["/Users/owner/Documents/cad/old.dwg".into(), "/Users/owner/Documents/cad/new.dwg".into()],
            "broken" => bail!("mdfind failed"),
            _ => vec![],
        })
    }
    fn timeline(&self, words: &str) -> Option<Result<String>> {
        self.asked.borrow_mut().push((SEARCH_TIMELINE.into(), words.into()));
        (!self.no_archive).then(|| Ok(format!("[10:02 Mic] we talked about {words}")))
    }
}

fn prompt() -> Prompt {
    let mut p = Prompt::default();
    p.stable("People Heimdall knows by name: Anna.\n\n").push("Now: 10:05. <transcript>\n[10:04 Me] there was a CAD drawing on my old laptop\n</transcript>");
    p
}

fn card(found: Value) -> Value {
    json!({
        "suggest": true, "topic": "CAD drawing from the old laptop",
        "questions": [{"text": "Should I open the drawing?", "options": ["Find the file", "Not now"], "multi_select": false}],
        "found": found, "handoff": "He half-remembers a CAD drawing; the file search found it."
    })
}

fn answer(v: Value) -> Answer { Answer { text: v.to_string(), usage: Usage::default(), usd: 0.0 } }

/// A scripted `ask`: answers in turn, every call kept.
fn scripted(answers: Vec<Result<Value>>) -> (RefCell<Vec<Call<'static>>>, RefCell<std::collections::VecDeque<Result<Value>>>) {
    (RefCell::new(vec![]), RefCell::new(answers.into()))
}

fn run_with(search: &Fake, answers: Vec<Result<Value>>) -> (Result<Verdict>, Vec<Call<'static>>) {
    let (calls, left) = scripted(answers);
    let verdict = run(MODEL, &prompt(), search, &mut |c| {
        calls.borrow_mut().push(c.clone());
        left.borrow_mut().pop_front().expect("no more calls scripted").map(answer)
    });
    (verdict, calls.into_inner())
}

#[test]
fn the_plan_names_searches_heimdall_runs_them_and_the_answer_reads_their_results() {
    let search = Fake::default();
    let plan = json!({"searches": [{"tool": "search_files", "words": "CAD drawing"}, {"tool": "search_timeline", "words": "old laptop"}], "answer": null});
    let found = json!([{"path": "/Users/owner/Documents/cad/old.dwg", "note": "the drawing"}, {"path": "/Users/owner/invented.dwg", "note": "never searched"}]);
    let (verdict, calls) = run_with(&search, vec![Ok(plan), Ok(card(found))]);
    // Heimdall's own searches ran, each once, with the plan's words in their plain form.
    assert_eq!(search.asked.borrow().clone(), [(SEARCH_FILES.to_owned(), "CAD drawing".to_owned()), (SEARCH_TIMELINE.to_owned(), "old laptop".to_owned())]);
    // Two calls: the plan in its schema, the answer in the tool loop's submit schema, both the suggester's job.
    assert_eq!(calls.len(), 2);
    assert_eq!((calls[0].job, calls[0].effort, calls[0].system), (JOB, EFFORT, SYSTEM));
    assert_eq!((calls[1].job, calls[1].effort, calls[1].system), (JOB, EFFORT, SYSTEM));
    assert_eq!(calls[0].schema, plan_schema());
    assert_eq!(calls[1].schema, submit_schema());
    assert!(calls.iter().all(|c| c.model == MODEL && c.history.is_empty() && c.session.is_none()));
    // Both start with the suggester's own user message; the second carries the results the searches gave.
    for c in &calls { assert!(c.prompt.text().starts_with(&prompt().text()), "{}", c.prompt.text()); }
    assert!(calls[0].prompt.text().contains("Step 1") && !calls[0].prompt.text().contains("<search_results>"));
    let second = calls[1].prompt.text();
    assert!(second.contains("<search tool=\"search_files\" words=\"CAD drawing\">\n/Users/owner/Documents/cad/old.dwg\n/Users/owner/Documents/cad/new.dwg\n</search>"), "{second}");
    assert!(second.contains("<search tool=\"search_timeline\" words=\"old laptop\">\n[10:02 Mic] we talked about old laptop\n</search>"), "{second}");
    // The verdict is the tool loop's: checked by `verify`, a path no search returned dropped.
    let Ok(Verdict::Card(s)) = verdict else { panic!("{verdict:?}") };
    assert_eq!(s.topic, "CAD drawing from the old laptop");
    assert_eq!(s.found, vec![Found { path: "/Users/owner/Documents/cad/old.dwg".into(), note: "the drawing".into() }]);
    assert_eq!(s.questions[0].options, ["Find the file", "Not now"]);
}

#[test]
fn no_search_needed_the_plan_answers_at_once_in_one_call() {
    let search = Fake::default();
    let quiet = json!({"suggest": false, "topic": "small talk", "questions": [{"text": "-", "options": ["a", "Not now"], "multi_select": false}], "found": [], "handoff": ""});
    let (verdict, calls) = run_with(&search, vec![Ok(json!({"searches": [], "answer": quiet}))]);
    assert_eq!(calls.len(), 1);
    assert!(search.asked.borrow().is_empty());
    assert_eq!(verdict.unwrap(), Verdict::Silent("quiet: small talk".into()));
    // A card given at once cites nothing: no search ran.
    let (verdict, _) = run_with(&search, vec![Ok(json!({"searches": [], "answer": card(json!([{"path": "/Users/owner/x.dwg", "note": "n"}]))}))]);
    let Ok(Verdict::Card(s)) = verdict else { panic!("{verdict:?}") };
    assert!(s.found.is_empty());
}

#[test]
fn a_malformed_plan_is_one_plain_failure_and_nothing_more_runs() {
    for (bad, why) in [
        (Ok(json!("not an object")), "no \"searches\" list"),
        (Ok(json!({"answer": null})), "no \"searches\" list"),
        (Ok(json!({"searches": "cad", "answer": null})), "no \"searches\" list"),
        (Ok(json!({"searches": [], "answer": null})), "named no search and gave no answer"),
        (Ok(json!({"searches": [{"tool": "web_search", "words": "cad"}, {"tool": "search_files", "words": "!!!"}], "answer": null})), "named no search and gave no answer"),
    ] {
        let search = Fake::default();
        let (verdict, calls) = run_with(&search, vec![bad]);
        let err = verdict.unwrap_err().to_string();
        assert!(err.contains(why), "{err}");
        assert_eq!(calls.len(), 1, "no second call after a bad plan");
        assert!(search.asked.borrow().is_empty(), "no search after a bad plan");
    }
    // Text that is not JSON at all (the T3 path cuts JSON out of a reply, but a fake may hand anything over).
    let err = parse_plan("Sure! I'd search for the CAD file.").unwrap_err();
    assert!(format!("{err:#}").starts_with("the search plan is not JSON"), "{err:#}");
    // The call's own failure is passed on as it is (the gate's pauses stay quiet in `suggest_done`).
    let (verdict, calls) = run_with(&Fake::default(), vec![Err(crate::background_gate::AgentOff.into())]);
    assert!(crate::background_gate::quiet(&verdict.unwrap_err()));
    assert_eq!(calls.len(), 1);
}

#[test]
fn a_run_makes_at_most_two_searches_whatever_the_plan_lists() {
    let search = Fake::default();
    let plan = json!({"searches": [
        {"tool": "search_files", "words": "cad drawing"},
        {"tool": "search_files", "words": "CAD  drawing"},
        {"tool": "web_search", "words": "cad"},
        {"tool": "search_timeline", "words": "laptop"},
        {"tool": "search_files", "words": "thesis"},
        {"tool": "search_timeline", "words": "anna"}
    ], "answer": null});
    assert_eq!(parse_plan(&plan.to_string()).unwrap(), Plan {
        searches: vec![(SEARCH_FILES, "cad drawing".into()), (SEARCH_TIMELINE, "laptop".into())], answer: None, dropped: 4 });
    let (verdict, calls) = run_with(&search, vec![Ok(plan), Ok(card(json!([])))]);
    assert!(verdict.is_ok());
    assert_eq!(search.asked.borrow().len(), MAX_SEARCHES);
    assert_eq!(calls[1].prompt.text().matches("<search tool=").count(), MAX_SEARCHES);
    // Words are cut to Spotlight's plain form before they run: four words, letters and digits.
    let p = parse_plan(&json!({"searches": [{"tool": "search_files", "words": "the old CAD file; drawing"}], "answer": null}).to_string()).unwrap();
    assert_eq!(p.searches, [(SEARCH_FILES, "the old CAD file".to_owned())]);
    // The plan's schema says so too.
    assert_eq!(plan_schema()["properties"]["searches"]["maxItems"], MAX_SEARCHES);
}

#[test]
fn a_failed_search_and_a_missing_archive_reach_the_answer_as_the_tool_loop_words_them() {
    let search = Fake { no_archive: true, ..Default::default() };
    let plan = json!({"searches": [{"tool": "search_files", "words": "broken"}, {"tool": "search_timeline", "words": "anna"}], "answer": null});
    let (_, calls) = run_with(&search, vec![Ok(plan), Ok(card(json!([])))]);
    let second = calls[1].prompt.text();
    assert!(second.contains("Search failed: mdfind failed") && second.contains("The archive is not available."), "{second}");
    let (_, calls) = run_with(&Fake::default(), vec![Ok(json!({"searches": [{"tool": "search_files", "words": "nothing here"}], "answer": null})), Ok(card(json!([])))]);
    assert!(calls[1].prompt.text().contains("No files found."));
}

/// The tool loop and the T3 path read one search the same way (`run_search`, which the tool loop's `run` calls).
#[test]
fn run_search_gives_the_tool_loops_texts() {
    let mut seen = vec![];
    let fake = Fake::default();
    assert_eq!(run_search(SEARCH_FILES, "cad drawing", &fake, &mut seen), "/Users/owner/Documents/cad/old.dwg\n/Users/owner/Documents/cad/new.dwg");
    assert_eq!(seen.len(), 2);
    assert_eq!(run_search(SEARCH_FILES, "zzz", &fake, &mut seen), "No files found.");
    assert_eq!(run_search("look", "x", &fake, &mut seen), "Unknown tool look.");
    let paths = Paths { home: PathBuf::from("/nonexistent-home"), data: PathBuf::from("/nonexistent-home/data"), archive: None };
    assert_eq!(run_search(SEARCH_TIMELINE, "anna", &paths, &mut seen), "The archive is not available.");
    assert_eq!(run_search(SEARCH_FILES, "!!!", &paths, &mut seen), "Search failed: no words to search for");
}

/// A scripted T3 for the real call path: each launched thread answers with the next reply.
struct SeqT3 {
    replies: Vec<String>,
    launched: std::sync::Mutex<Vec<Value>>,
}
#[async_trait::async_trait]
impl crate::background_call::t3::Calls for SeqT3 {
    async fn call(&self, name: &str, args: Value, _deadline: Duration) -> Result<Value> {
        Ok(match name {
            "t3_project_list" => json!({"projects": [], "nextCursor": null}),
            "t3_project_create" => json!({"projectId": "p-bg"}),
            "t3_thread_launch" => {
                let mut l = self.launched.lock().unwrap();
                l.push(args);
                json!({"threadId": format!("th-{}", l.len()), "runId": format!("run-{}", l.len()), "status": "running"})
            }
            "t3_thread_wait" => json!({"status": "completed", "timedOut": false}),
            "t3_thread_read" => {
                let n: usize = args["threadId"].as_str().unwrap().trim_start_matches("th-").parse().unwrap();
                let items = if args.get("afterPosition").is_some() { json!([]) } else {
                    json!([{"position": 1, "itemId": format!("a{n}"), "type": "assistant_message", "text": self.replies[n - 1], "status": "completed"}])
                };
                json!({"thread": {"status": "idle", "pendingRequestCount": 0, "latestRunId": format!("run-{n}")}, "items": items, "hasMore": false})
            }
            "t3_thread_interrupt" | "t3_thread_organize" => json!({}),
            other => bail!("unexpected T3 call {other}"),
        })
    }
}

/// `ask` on a T3 endpoint: two `[heimdall-bg] suggester` threads through the shared call path, each with its schema,
/// the second with the search's result, and the card out of the second answer.
#[test]
fn ask_on_a_t3_endpoint_runs_the_two_calls_through_t3() {
    use crate::background_call::t3 as bt3;
    let dir = tempfile::tempdir().unwrap();
    let plan = json!({"searches": [{"tool": "search_timeline", "words": "cad drawing"}], "answer": null});
    let fake = std::sync::Arc::new(SeqT3 { replies: vec![format!("```json\n{plan}\n```"), card(json!([])).to_string()], launched: Default::default() });
    bt3::set_calls(fake.clone(), dir.path().join(bt3::PROJECT_DIR), bt3::Limits { total: Duration::from_secs(5), slice: Duration::from_millis(10), cleanup: Duration::from_millis(500) });
    crate::background_model::publish(&crate::background_model::BackgroundModel { provider: "t3:claudeAgent_2".into(), id: MODEL.into() }, &[]);
    crate::background_model::publish_efforts(&[]);
    let e = crate::background_model::endpoint();
    assert!(ui::t3_instance(e.provider).is_some() && e.key.is_some());
    let paths = Paths { home: dir.path().join("home"), data: dir.path().join("data"), archive: None };
    let verdict = ask(&e, prompt(), &paths).unwrap();
    let Verdict::Card(s) = verdict else { panic!("{verdict:?}") };
    assert_eq!(s.topic, "CAD drawing from the old laptop");
    let launched = fake.launched.lock().unwrap().clone();
    assert_eq!(launched.len(), 2);
    for l in &launched {
        assert!(l["title"].as_str().unwrap().starts_with("[heimdall-bg] suggester "), "{l}");
        assert_eq!(l["modelSelection"]["options"]["effort"], EFFORT);
    }
    let (first, second) = (launched[0]["message"].as_str().unwrap(), launched[1]["message"].as_str().unwrap());
    assert!(first.contains("Use no tools") && first.contains(&plan_schema().to_string()) && first.contains("Step 1"), "{first}");
    assert!(second.contains(&submit_schema().to_string()) && second.contains("<search tool=\"search_timeline\" words=\"cad drawing\">\nThe archive is not available.\n</search>"), "{second}");
    crate::background_model::publish(&crate::background_model::BackgroundModel::default(), &[]);
}
