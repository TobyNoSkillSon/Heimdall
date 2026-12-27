//! Outside-client T3 control. No borrowed provider credentials or T3 database access.
pub mod client;
/// Crewmates (Toby, 14 Nov 17:09): permanent workers Heimdall owns, each a T3 thread it can re-attach or re-create.
pub mod crew;
/// Account failover for tasks that fail on a Claude usage limit (bug note 2026-11-06T12-26-36).
pub mod failover;
/// The relay-only agent: harness trouble on the relay and crew threads, moved through T3's own tools (harness lane, 20 Nov).
pub mod harness;
/// Finding T3 Code on this Mac and installing it (the setup wizard).
pub mod install;
pub mod setup;
// ---- t3native ---- the journal's capture triggers (no-ops in the other editions)
pub mod journal_triggers;
pub mod quiet;
/// What a task's Claude session is really doing, from T3's provider event log (islands1204).
pub mod session;
mod surface;
pub mod observer;
pub mod orchestrator;
pub mod text;
pub mod threads;
/// Which task results reached Toby, milestone by milestone, and which were missed and come back (bug notes 2026-11-14T09-16-42, 2026-12-15T02-53-07).
pub mod told;
/// Watchers a task leaves running after its turn, found by process (bug note 2026-12-09T22-56-58).
pub mod watchers;
pub mod workers;
pub use client::{Client, CredentialStore, Keychain};
pub use workers::{ApprovalWait, Workers};


pub(crate) use agent::{body_digest, now_ms};

/// An approval a thread really waits on: the card's tool call id and text (the command and Claude's reason), when its
/// card is in the thread's activity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Approval {
    pub call: Option<String>,
    pub text: Option<String>,
}

/// How many of a thread's last activity items are read for a waiting approval card (`waits_on_approval`).
pub const APPROVAL_TAIL: u64 = 300;
/// Whether a thread whose `pendingRequestCount` is above its open questions really waits on an approval, and which.
/// Heimdall's Claude permission hook answers its own threads' prompts (`heimdall_emergency::approvals`); T3 still shows
/// its card for the same prompt and never closes it, so the count stays up after the command ran (live check 28 Oct;
/// bug note 2026-11-04T18-30-26: the hook approved the beauty climb's rm prompt at 17:55:23, the command ran the same
/// second, and the card sat "Waiting for approval" until Toby clicked it at 17:58). A card whose tool call has run is
/// answered; `counted` (the approvals T3 counts) above the answered cards, or a card not run, still waits
/// (`text::approval_wait`). `row` is the thread as T3 listed or read it: the answer is kept per thread until its
/// `updatedAt` or `pendingRequestCount` changes, so a card left open costs one activity read, not one per pass.
pub(crate) async fn waits_on_approval(client: &Client, thread: &str, row: &serde_json::Value, counted: u64) -> anyhow::Result<Option<Approval>> {
    Ok(look_at_count(client, thread, row, counted).await?.0)
}
/// The same read: the approval waited on, and whether the whole count is leftovers (`text::count_stale`).
pub(crate) async fn look_at_count(client: &Client, thread: &str, row: &serde_json::Value, counted: u64) -> anyhow::Result<(Option<Approval>, bool)> {
    type Look = (Option<Approval>, bool);
    static KNOWN: std::sync::Mutex<Option<std::collections::HashMap<String, (String, Look)>>> = std::sync::Mutex::new(None);
    let key = format!("{}|{}|{counted}", row["updatedAt"], row["pendingRequestCount"]);
    if let Some((k, look)) = KNOWN.lock().unwrap().get_or_insert_with(Default::default).get(thread) {
        if *k == key { return Ok(look.clone()); }
    }
    // The thread's last items (bug notes 2026-11-17T10-49-51, 18-55-03): a card that holds a live run is among them,
    // and a long thread's first pages never reach it. `itemCount` is on the read shell and the list row alike.
    let mut items = Vec::new();
    let mut after: Option<u64> = row["itemCount"].as_u64().and_then(|n| n.checked_sub(APPROVAL_TAIL)).filter(|s| *s > 0);
    for _ in 0..20 {
        let mut args = serde_json::json!({"threadId":thread,"view":"activity","limit":100,"maxCharsPerItem":1,"runLimit":1});
        if let Some(a) = after { args["afterPosition"] = a.into(); }
        let page = client.call("t3_thread_read", args).await?;
        items.extend(page["items"].as_array().cloned().unwrap_or_default());
        after = page["nextPosition"].as_u64();
        if page["hasMore"] != true || after.is_none() { break; }
    }
    let (waits, card) = text::approval_wait(&items, counted);
    let waits = if !waits {
        None
    } else {
        // The card's own text: the command and the reason Claude asks. A failed read still reports the wait.
        let text = match &card {
            Some(id) => client
                .call("t3_thread_read", serde_json::json!({"threadId":thread,"view":"activity","itemId":id,"limit":1,"maxCharsPerItem":600,"runLimit":1}))
                .await
                .ok()
                .and_then(|r| r["items"].as_array().and_then(|i| i.first()).and_then(|i| i["text"].as_str()).map(text::approval_text))
                .filter(|t| !t.is_empty()),
            None => None,
        };
        Some(Approval { call: card.as_deref().and_then(text::approval_call), text })
    };
    let mut known = KNOWN.lock().unwrap();
    let known = known.get_or_insert_with(Default::default);
    if known.len() > 500 { known.clear(); }
    let look = (waits, text::count_stale(&items, counted));
    known.insert(thread.to_owned(), (key, look.clone()));
    Ok(look)
}

/// T3's one pending-request tool since 0.1.6 (bug note 2026-11-02T14-56-51-3): `t3_pending_request` with `action`
/// list, read or respond took the place of one tool per operation (`_list`, `_read`, `_respond`). It lists questions only:
/// approvals are not listed and it cannot answer one (its own description says so).
pub const PENDING_REQUEST: &str = "t3_pending_request";
/// The ids of a thread's pending questions.
pub async fn question_ids(client: &Client, thread: &str) -> anyhow::Result<Vec<String>> {
    let r = client.call(PENDING_REQUEST, serde_json::json!({"action":"list","threadId":thread})).await?;
    Ok(r["requestIds"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect())
}
/// One pending question: `{requestId, questions: [...]}`.
pub async fn read_question(client: &Client, thread: &str, request: &str) -> anyhow::Result<serde_json::Value> {
    client.call(PENDING_REQUEST, serde_json::json!({"action":"read","threadId":thread,"requestId":request})).await
}
/// Answers one pending question (`answers`: question id to label, labels or text).
pub async fn answer_question(client: &Client, thread: &str, request: &str, answers: serde_json::Value) -> anyhow::Result<serde_json::Value> {
    client.call(PENDING_REQUEST, serde_json::json!({"action":"respond","threadId":thread,"requestId":request,"answers":answers})).await
}

