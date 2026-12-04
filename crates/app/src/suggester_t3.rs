//! Suggestions on a T3 instance (Heimdall T3's only backend; Suggestions working in Heimdall T3, fully).
//! A T3 background thread cannot call Heimdall's tools (`background_call::t3`), so the tool loop becomes two short
//! stateless T3 calls through the shared call path (`background_call::ask`, one `[heimdall-bg] suggester` thread each),
//! with Heimdall running the searches between them:
//!
//! 1. The plan (`plan_call`): the suggester's own system prompt and user message, and a note that this run has two
//!    steps. It answers `plan_schema`: up to `MAX_SEARCHES` searches (`search_files` or `search_timeline`, one to four
//!    plain words each), or none and the `submit_suggestion` answer at once.
//! 2. The searches run here with the tool loop's own code (`run_search`, the same text the model reads there); extra,
//!    repeated, unknown or wordless searches are left out (`parse_plan`), so a run never makes more than two.
//! 3. The answer (`answer_call`): the same system prompt and user message, the results, and `submit_schema` as its
//!    schema. `verify` checks it exactly as it checks the tool loop's `submit_suggestion` input, cited paths included,
//!    so the log, the island card and the notices after it are unchanged.
//!
//! A plan that is not JSON or has no `searches` list, or that names no search and gives no answer, is one plain error
//! (`suggest_done` logs it like any failed pass). Each call is one ledger line at $0, like every T3 call.

use super::*;

/// Call 1's answer: the searches to run, or none and the answer.
pub fn plan_schema() -> Value {
    let mut answer = submit_schema();
    answer["type"] = json!(["object", "null"]);
    answer["description"] = json!(format!("null when you list searches; with no searches, the {SUBMIT} answer now."));
    json!({
        "type": "object",
        "properties": {
            "searches": {
                "type": "array",
                "maxItems": MAX_SEARCHES,
                "description": "The searches the card would depend on, run by Heimdall; empty when none is needed.",
                "items": {
                    "type": "object",
                    "properties": {
                        "tool": {"type": "string", "enum": [SEARCH_FILES, SEARCH_TIMELINE]},
                        "words": {"type": "string", "description": "One to four plain words."}
                    },
                    "required": ["tool", "words"],
                    "additionalProperties": false
                }
            },
            "answer": answer
        },
        "required": ["searches", "answer"],
        "additionalProperties": false
    })
}

/// Step 1's note, after the suggester's user message.
fn plan_note() -> String {
    format!(
        "\n\nThis run has two steps, and you call no tools in either: Heimdall runs the searches for you. Step 1, now: if the card \
would depend on a search, list at most {MAX_SEARCHES} in \"searches\" (\"tool\": \"{SEARCH_FILES}\" or \"{SEARCH_TIMELINE}\", \"words\": \
one to four plain words) and set \"answer\" to null; Heimdall then sends their results and asks for your answer. If no search is \
needed, leave \"searches\" empty and put the {SUBMIT} answer in \"answer\" now (\"suggest\": false shows nothing)."
    )
}

/// Step 2's note: the searches' results, after the suggester's user message.
fn answer_note(results: &[(&str, String, String)]) -> String {
    let found: String = results.iter().map(|(tool, words, text)| format!("<search tool=\"{tool}\" words=\"{words}\">\n{text}\n</search>\n")).collect();
    format!(
        "\n\nStep 2 of 2: Heimdall ran the searches you asked for; their results are below. No more searches can run. Give the \
{SUBMIT} answer now. Every path in \"found\" must be copied exactly from these results.\n<search_results>\n{found}</search_results>"
    )
}

fn call_with(model: &str, prompt: &Prompt, note: String, schema: Value) -> background_call::Call<'static> {
    let mut prompt = prompt.clone();
    prompt.push(note);
    background_call::Call { job: JOB, model: model.to_owned(), system: SYSTEM, schema, effort: EFFORT, prompt, history: Vec::new(), session: None }
}

/// Call 1: the plan.
pub fn plan_call(model: &str, prompt: &Prompt) -> background_call::Call<'static> { call_with(model, prompt, plan_note(), plan_schema()) }

/// Call 2: the answer, in the tool loop's `submit_suggestion` schema. `results`: each search's tool, words and text.
pub fn answer_call(model: &str, prompt: &Prompt, results: &[(&str, String, String)]) -> background_call::Call<'static> {
    call_with(model, prompt, answer_note(results), submit_schema())
}

/// Call 1's answer, read.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    /// The searches to run, at most `MAX_SEARCHES`: the tool and its words (`query`'s plain form).
    pub searches: Vec<(&'static str, String)>,
    /// The answer given at once (an object), when no search is named.
    pub answer: Option<Value>,
    /// Searches left out: over the limit, repeated, an unknown tool, or no words.
    pub dropped: usize,
}

/// Reads call 1's answer. Not JSON, or no `searches` list: an error.
pub fn parse_plan(text: &str) -> Result<Plan> {
    let v: Value = serde_json::from_str(text).context("the search plan is not JSON")?;
    let Some(list) = v["searches"].as_array() else { bail!("the search plan has no \"searches\" list") };
    let (mut searches, mut dropped): (Vec<(&'static str, String)>, usize) = (vec![], 0);
    for s in list {
        let tool = match s["tool"].as_str() {
            Some(SEARCH_FILES) => SEARCH_FILES,
            Some(SEARCH_TIMELINE) => SEARCH_TIMELINE,
            _ => { dropped += 1; continue }
        };
        let Some(words) = s["words"].as_str().and_then(query) else { dropped += 1; continue };
        if searches.len() >= MAX_SEARCHES || searches.iter().any(|(t, w)| *t == tool && w.eq_ignore_ascii_case(&words)) { dropped += 1; continue }
        searches.push((tool, words));
    }
    Ok(Plan { searches, answer: v.get("answer").filter(|a| a.is_object()).cloned(), dropped })
}

/// One Suggestions run on T3: the plan (`ask` with `plan_call`), its searches on `search`, the answer (`ask` with
/// `answer_call`), checked by `verify`. `ask` is `background_call::ask_blocking` on the T3 endpoint; a fake in tests.
pub fn run(model: &str, prompt: &Prompt, search: &dyn Search, ask: &mut dyn FnMut(&background_call::Call<'static>) -> Result<background_call::Answer>) -> Result<Verdict> {
    let plan = parse_plan(&ask(&plan_call(model, prompt))?.text)?;
    if plan.dropped > 0 {
        eprintln!("Suggester: {} of the plan's searches left out (over {MAX_SEARCHES}, repeated, unknown or without words)", plan.dropped);
    }
    if plan.searches.is_empty() {
        let Some(answer) = plan.answer else { bail!("the search plan named no search and gave no answer") };
        return verify(&answer.to_string(), &[]);
    }
    let mut seen = vec![];
    let results: Vec<(&str, String, String)> = plan.searches.iter().map(|(tool, words)| (*tool, words.clone(), run_search(tool, words, search, &mut seen))).collect();
    verify(&ask(&answer_call(model, prompt, &results))?.text, &seen)
}

#[cfg(test)]
#[path = "suggester_t3_tests.rs"]
mod tests;
