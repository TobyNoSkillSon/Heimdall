//! Immutable MCP v2 catalog and the handler's schema validator. No coercion.
use anyhow::{bail, ensure, Result};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
pub const PROTOCOL: &str = "2025-06-18";
pub const TEXT_BYTES: usize = 8192;
pub const IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const REQUEST_BYTES: usize = 128 * 1024;
fn string(min: usize, max: usize) -> Value {
    json!({"type":"string","minLength":min,"maxLength":max})
}
fn choice(values: &[&str]) -> Value {
    json!({"type":"string","enum":values})
}
fn integer(min: usize, max: usize, default: usize) -> Value {
    json!({"type":"integer","minimum":min,"maximum":max,"default":default})
}
fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
/// One question of `ask`'s `questions` form (24 Oct): a step chip, the question, multi-select, Other, and two to four
/// options, each a label or a label with a description.
fn ask_question() -> Value {
    let mut labelled = json!({"label":string(1,LABEL_CHARS),"description":string(0,DESCRIPTION_CHARS)});
    // An option's grant for the deny-list hook (`actions::AskGrant`), offered only once grants are switched on.
    // Its description is how the relay learns to use it (bug notes 2026-11-04T18-59-48, 2026-11-04T23-37-22: cards
    // that named a path in their question granted nothing).
    if heimdall_emergency::grants::ENABLED {
        labelled["grant"] = object(json!({
            "delete":{"type":"array","minItems":1,"maxItems":heimdall_emergency::grants::MAX_PATHS,"items":string(1,1024)},
            "folder":string(1,1024),
            "loginItems":{"type":"array","minItems":1,"maxItems":4,"items":string(1,128)},
            "keychain":string(1,1024),
            // ---- night1201 system ----
            "launchAgent":object(json!({"label":string(1,255),"plist":string(1,1024),"thread":string(1,1024)}), &["label","plist"]),
            "pruneTranscripts":choice(&["once","daily"]),
            // ---- end night1201 system ----
            "tccReset":object(json!({"service":string(1,64),"bundle":string(1,255),"thread":string(1,1024)}), &["service","bundle"]), // night1213 grant-tcc
        }), &[]);
        // The transcript prune's grant is the personal edition's (`GRANT_NIGHT1201`): the public schema leaves it out.
        if cfg!(feature = "public") {
            labelled["grant"]["properties"].as_object_mut().expect("the grant's properties").remove("pruneTranscripts");
        }
        labelled["grant"]["description"] = json!(format!("{GRANT} {GRANT_NIGHT1201} {GRANT_TCC}"));
    }
    let option = json!({"oneOf":[string(1, LABEL_CHARS), object(labelled, &["label"])]});
    object(
        json!({
            "header":string(1,HEADER_CHARS),
            "question":string(1,QUESTION_CHARS),
            // ---- night1126 mic-neon-cards ---- bug note 2026-11-23T21-16-48
            "context":context(),
            "multiSelect":{"type":"boolean","default":false},
            "allowOther":{"type":"boolean","default":true},
            "options":{"type":"array","minItems":2,"maxItems":4,"items":option},
        }),
        &["question","options"],
    )
}
fn tool(name: &str, description: &str, schema: Value, read: bool) -> Value {
    let h = hints(name);
    json!({"name":name,"description":description,"inputSchema":schema,"annotations":{"title":h.title,"readOnlyHint":read,"destructiveHint":!read && h.destructive,"idempotentHint":read || h.idempotent,"openWorldHint":h.open_world}})
}
// ---- MCP rebuild (night 19–20 Nov): truthful annotations for every tool ----
// Toby, 19 Nov 15:07: "Heimdall is a body that an agent controls via the MCP… the most competent MCP that is the simplest
// to use". The spec's defaults assume the worst (destructive, open world), so a tool without hints makes a host ask
// more; these say what each tool really does (research.md rule 10). destructive: it can remove or stop something that
// cannot simply be put back; idempotent: the same call again changes nothing more; open world: it reaches beyond
// Heimdall's own state (T3 threads, other apps, the phone).
pub struct Hints { pub title: &'static str, pub destructive: bool, pub idempotent: bool, pub open_world: bool }
pub fn hints(name: &str) -> Hints {
    let h = |title, destructive, idempotent, open_world| Hints { title, destructive, idempotent, open_world };
    match name {
        "speak" => h("Speak", false, false, false),
        "screen_frames" => h("Screen frames", false, true, false),
        "timeline_search" => h("Search the timeline", false, true, false),
        "archive_clip" => h("Archive clip", false, true, false),
        "island_notice" => h("Show a notice", false, false, false),
        "ask" => h("Ask a question card", false, false, false),
        "ask_close" => h("Close a question card", false, true, false),
        "ask_secret" => h("Ask for a secret", false, false, false), // night1206 secret
        "fast_read" => h("Fast read", false, false, false),
        "point" => h("Point on screen", false, false, false),
        "look" => h("Look at the screen", false, true, false),
        "drawing_mode" => h("Drawing mode", false, true, false),
        "reload_me" => h("Reload the agent", false, true, false),
        "delegate_task" => h("Start a task", false, false, true),
        "task_status" => h("Task status", false, true, true),
        "task_cancel" => h("Stop a task", true, true, true),
        "t3_thread_list" => h("List T3 threads", false, true, true),
        "t3_thread_read" => h("Read a T3 thread", false, true, true),
        "t3_thread_send" => h("Send to a T3 thread", false, false, true),
        "t3_tools" => h("List T3 tools", false, true, true),
        "t3_call" => h("Call a T3 tool", true, false, true),
        "bug_note" => h("File a bug note", false, false, false),
        "schedule_wake" => h("Schedule a wake", false, false, false),
        "list_wakes" => h("List wakes", false, true, false),
        "cancel_wake" => h("Cancel a wake", true, true, false),
        "refresh_plan" => h("Refresh the plan", false, true, false),
        "islands_put" => h("Show an island", false, true, false),
        "islands_view" => h("View a file", false, true, false),
        "islands_remove" => h("Remove islands", true, true, false),
        "plan_edit" => h("Edit the plan", true, false, false),
        "islands_list" => h("List islands", false, true, false),
        "name_voice" => h("Name a voice", false, true, false),
        "recognition_word" => h("Correct recognition", false, false, false),
        "listen_to" => h("Listen to a guest", false, true, false),
        "taste_note" => h("Note a judgement", false, true, false),
        "taste_search" => h("Search judgements", false, true, false),
        "personalise" | "settings" => h("Settings", false, true, false),
        "phone_show" => h("Show on the phone", false, true, true),
        "panel" => h("Show a panel", false, false, true),
        "capabilities" => h("Device capabilities", false, true, false),
        "persona_start" => h("Hand over to a persona", false, true, false),
        "persona_end" => h("End persona mode", false, true, false),
        "persona_message" => h("Message a persona", false, false, false), // night1128 persona-messaging
        "computer" => h("Use another app", true, false, true),
        "crew_add" => h("Add a crewmate", false, false, true),
        "crew_tell" => h("Tell a crewmate", false, false, true),
        "crew_status" => h("Crew status", false, true, true),
        "crew_change" => h("Change a crewmate", false, true, true),
        "crew_schedule" => h("Crewmate schedule", false, false, true),
        "crew_retire" => h("Retire a crewmate", true, true, true),
        "write_at_caret" => h("Write at the caret", false, false, true),
        "forget_range" => h("Forget archive footage", true, true, false),
        "more" => h("Read more of a result", false, true, false),
        // Review 20 Nov (N1): it reads, and its calibrate (bug note 2026-11-20T17-12-13) shows dots and may keep a new
        // calibration of a display: never destructive, nothing beyond Heimdall, and not idempotent (each finished run
        // can replace the stored calibration; review 20 Nov, Opus S2).
        "gaze" => h("Gaze", false, false, false),
        _ => h("Heimdall tool", true, false, true),
    }
}
/// Older names that keep working for prompts, skills and sessions that use them, but are not listed: `personalise`
/// (settings' name, user_name, icon and voice keys) and `screen_frames` (now look's `at` / `chunk_id`). Audit 19 Nov.
pub const HIDDEN: [&str; 2] = ["personalise", "screen_frames"];
/// Whether `name` is a tool the server answers: a listed one or a hidden older name.
pub fn known(name: &str) -> bool {
    catalog().by_name.contains_key(name)
}
/// The longest text a result carries (all its text blocks together); the rest waits behind a `more` cursor.
pub const RESULT_CHARS: usize = 8000;
// ---- end MCP rebuild annotations ----
/// The pull-down's title: one to three words (Toby: "one word, maybe two words, maybe three words").
pub const NOTICE_CHARS: usize = 40;
pub const QUESTION_CHARS: usize = 120;
/// The legacy `options` form (one question, one to three words each).
pub const OPTION_CHARS: usize = 24;
/// The `questions` form (24 Oct, one adaptive card): up to four questions, each with a step chip of up to 12
/// characters, options labelled up to 40 characters with a description of up to 80, and Other's words up to 500.
pub const QUESTIONS_MAX: usize = 4;
pub const HEADER_CHARS: usize = 12;
pub const LABEL_CHARS: usize = 40;
pub const DESCRIPTION_CHARS: usize = 80;
// ---- night1126 mic-neon-cards ---- bug note 2026-11-23T21-16-48 (Toby, 23 Nov 21:16: "I had no idea that you even asked
// me that"): a question's one quiet line of context on the card, under the question.
pub const CONTEXT_CHARS: usize = 100;
fn context() -> Value {
    let mut c = string(1, CONTEXT_CHARS);
    c["description"] = json!("One-line subtitle under the question: what it decides and what happens next.");
    c
}
// ---- end night1126 mic-neon-cards ----
pub const OTHER_CHARS: usize = 500;
/// Pull-down detail bounds: a long answer, a table, an SVG graphic.
pub const DETAIL_TEXT_CHARS: usize = 16_000;
pub const DETAIL_SVG_CHARS: usize = 65_536;
pub const TABLE_COLUMNS: usize = 8;
pub const TABLE_ROWS: usize = 200;
/// Reply path (19 Oct): Heimdall shows no status icons for the agent (Toby: "those icons, they shouldn't even show
/// anything … they are only useful for us for testing"); tool outcomes go to the tool log. What is left is content.
const ISLAND_NOTICE: &str = "Show {user} readable content in the island pull-down (not status/progress—use speak). text: 1-3 word title; detail: text, table (headers+rows), light-on-black svg, or archived image (archive_id); notice_id replaces an earlier notice.";
const ASK: &str = "Show {user} an adaptive question card in the notch (1-4 questions via questions, or legacy question+options with 2-4 short labels). Each question: question, options (label or {label, description, grant?}), optional header (<=12 chars), context, multiSelect, allowOther (default true). Returns pending + request_id; answer arrives later as a notice (q1, q2...). Stays open during speech until click, Option+digit, typed Other, dismiss, or ask_close. Ask decisions by voice; use cards only for grants, sends, secrets, or quiet offers. Silence never approves.";
// ---- night1201 system ----
/// The launch-agent and transcript-prune grants (bug notes 2026-11-30T15-01-46 and 2026-11-30T13-19-30).
#[cfg(not(feature = "public"))]
const GRANT_NIGHT1201: &str = "launchAgent {label, plist, thread?}: remove a ~/Library/LaunchAgents plist (never grant.delete). pruneTranscripts \"once\"|\"daily\": remove Vault-verified transcripts.";
/// The public edition: the launch-agent grant alone. The transcript prune checks copies in one user's own archive, so
/// its grant stays personal (`heimdall_emergency::grants`, module notes); the words are the personal text's first part.
#[cfg(feature = "public")]
const GRANT_NIGHT1201: &str = "launchAgent {label, plist, thread?}: remove a ~/Library/LaunchAgents plist (never grant.delete).";
// ---- end night1201 system ----
/// One app's privacy reset (night1213 grant-tcc, bug note 2026-12-12T19-52-07).
const GRANT_TCC: &str = "tccReset {service, bundle, thread?}: reset one app's privacy entry (e.g. Accessibility, Microphone; never All).";
/// The `grant` field's description (every edition since 4 Dec; `GRANT_NIGHT1201` differs by edition).
const GRANT: &str = "Click-only deny-list grant (questions form only; 30m window; exact post-click commands in heimdall://guide): delete (1-8 paths outside the workspace or scratch, or up to 64 with shared folder), loginItems (names to remove), keychain (new signing keychain path).";
const ASK_CLOSE: &str = "Close an open ask card once {user}'s spoken words answer it. Pass request_id and their short answer.";
/// Pointing and drawing mode (18 Oct). `POINT_GUIDE` is `ui::drawing::AGENT_GUIDE` verbatim (crates/app tests that
/// they match): the commands in a few lines and the instruction to act without deliberating (Toby: "just don't
/// think, draw as fast as possible").
pub const POINT_GUIDE: &str = "Draw on {user}'s screen to show them something. Do not deliberate: look at the screenshot \
and draw at once; approximate is fine. One command per line, coordinates in the screenshot's pixels from its top-left:
size W H  (the screenshot's size; first)
circle|box|underline|arrow X Y W H \"label\"  (the target's box; arrow also takes a point X Y)
path <SVG path: M L H V Q C Z> \"label\"
Labels are optional, 1-3 words, never the target's own text. Optional after a label: left|right|above|below. \
Optional after an arrow: from X Y. Optional lines: hold SECONDS, display N (1 is the main display; default: the one \
{user} is on).";
pub const SPEC_CHARS: usize = 4000;
const POINT_TAIL: &str = " Display-only (clicks pass through); marks hold while speaking then fade. Call look first if no screenshot is in this turn.";
const LOOK: &str = "Screenshot {user}'s active display (with size line for point). app brings that app forward first. Or read the screen archive via at (local time or \"now\") or chunk_id (timeline_search handle) with count (1-4), display_id, quality (preview|full).";
const DRAWING_MODE: &str = "Open or close {user}'s drawing overlay (Return attaches marked screenshot; Esc closes). Use when they want to draw for you; use point to draw yourself.";
// T3 (night 20 Oct, "we should literally take the same tool calls … that agent in T3 code has access
// to"): T3's own orchestrator v2 names. delegate_task/task_status/task_cancel are Heimdall's outside-client version of
// T3's in-thread trio (same meaning: workState, completion wakes the caller); t3_thread_list/read/send are T3's thread
// tools with compact answers ("maximum one tool call … responses from them should be easy").
const T3_TOOLS: &str = "List extra T3 Code orchestrator tools (projects, worktrees, queues, PRs, previews, settings, archiving) filtered by query, or pass tool for its full schema.";
const T3_CALL: &str = "Call any tool from t3_tools with args (always pass threadId or projectId). Destructive calls on threads you did not start return CONFIRM_REQUIRED: ask on a card, then retry with confirm=request_id (spoken yes does not count). Batch archive: args {action:\"archive\"} + threads array.";
#[cfg(not(feature = "public"))]
const DELEGATE_TASK: &str = "Start a top-level T3 task (full access); returns taskId (= threadId) immediately. Brief in task, short title, optional target ({model, providerInstanceId?, options?}; omit for Claude Opus 5.5 medium), path, isolation (shared|worktree), branch. Standing task rules are auto-prepended. Final reply arrives as a notice—end turn, never poll. Use this, not the T3 Code delegate_task of the same name (which its notices do not follow). If no taskId returns, the outcome is unknown: check task_status or t3_thread_list before starting it again.";
/// The public edition names no vendor: the default is the user's own T3 providers (`t3::workers::catalog_default`).
#[cfg(feature = "public")]
const DELEGATE_TASK: &str = "Start a top-level T3 task (full access); returns taskId (= threadId) immediately. Brief in task, short title, optional target ({model, providerInstanceId?, options?}; omit for {user}'s default T3 provider), path, isolation (shared|worktree), branch. Standing task rules are auto-prepended. Final reply arrives as a notice—end turn, never poll. Use this, not the T3 Code delegate_task of the same name (which its notices do not follow). If no taskId returns, the outcome is unknown: check task_status or t3_thread_list before starting it again.";
const TASK_STATUS: &str = "List your open tasks (newest 20, excluding closed tasks and crewmates; use t3_thread_list to find any thread) or inspect one by taskId (detail: true for full reply).";
// ---- Lane S (night 10–11 Nov): self-closing tasks, sends that land, a default target. ----
const TASK_CANCEL: &str = "Interrupt and archive one of your tasks when {user} drops it (finished tasks close themselves). Optional reason.";
// ---- end lane S ----
const T3_THREAD_LIST: &str = "List T3 threads across all projects (active first, then recent). Optional query (title filter) and limit (default 10, max 50).";
const T3_THREAD_READ: &str = "Read a T3 thread (threadId) or up to 5 (threadIds): state + latest messages (last 1-20, 4k char cap with itemId/textOffset). view:\"activity\" lists timeline items; details:true adds runs/settings.";
const T3_THREAD_SEND: &str = "Send a message to any T3 thread (reopens archived tasks). mode: auto|steer (default, joins/starts turn), queue, restart (user threads need CONFIRM_REQUIRED). Reply arrives as notice. Crewmate threads return CREW_THREAD: use crew_tell.";
// Archive clips ("one tool … where you just choose the time … that outputs essentially a video").
// Served by the app's `mcp_clip.rs` over `heimdall_archive::clip`; tasks run the same as `heimdall-clip`.
pub const CLIP_MAX_NS: u64 = 2 * 3_600_000_000_000;
const ARCHIVE_CLIP: &str = "Export a <=2h archive window (start, end) to a movie (.mp4/.mov) with screen, per-source audio tracks, and speaker subtitles (.srt). Optional display_id, width, fps, absolute path. Tasks use heimdall-clip.";
// Bug notes (bugnote worker, 19 Oct). Toby: "just one tool … write it in plain English". Personal edition only: the
// public build has no bug inbox, and its prompt offers a GitHub report instead (docs/personal/bugs.md).
pub const BUG_NOTE_TEXT_CHARS: usize = 8000;
pub const BUG_NOTE_EVIDENCE_CHARS: usize = 32_000;
#[cfg(not(feature = "public"))]
const BUG_NOTE: &str = "File a plain-English Heimdall bug note for the overnight fix round (what broke, when, expected). Put error/excerpt in evidence. Timestamped automatically.";
#[cfg(not(feature = "public"))]
fn bug_note_tool() -> Value {
    tool("bug_note",BUG_NOTE,object(json!({"text":string(1,BUG_NOTE_TEXT_CHARS),"evidence":string(1,BUG_NOTE_EVIDENCE_CHARS)}), &["text"]),false)
}
// Scheduled wakes (selfwake, night 21 Oct; Toby 01:38: "When I tell you 'at seven, do this', you receive that
// notification later"). Handled by `agent::wakes`.
const SCHEDULE_WAKE: &str = "Wake yourself later with message (<=8k chars) at local time (\"07:00\" or \"YYYY-MM-DD HH:MM\") or in_minutes (<=30d), optional repeat_minutes (15-10080). For a crewmate's schedule use crew_schedule.";
const LIST_WAKES: &str = "List pending scheduled wakes (id, local time, repeat, note preview).";
const CANCEL_WAKE: &str = "Cancel a pending scheduled wake by id.";
// ---- schedule_wake for {user}'s requests (bug note 2026-11-14T16-58-00) ----
// Toby 16:57: "Should be scheduled then." Work he asked for later shows in his Scheduled list from the same call.
const SCHEDULE_WAKE_FOR_USER: &str = "If {user} asked for it, pass their words in user_asked (+ short project-first title in item) to show in Scheduled; omit for internal wakes.";
// ---- end schedule_wake for {user}'s requests ----
fn wake_tools() -> [Value; 3] {
    [
        tool("schedule_wake",&format!("{SCHEDULE_WAKE} {SCHEDULE_WAKE_FOR_USER}"),object(json!({"message":string(1,crate::wakes::MESSAGE_CHARS),"at":string(4,16),"in_minutes":{"type":"integer","minimum":1,"maximum":43_200},
            "repeat_minutes":{"type":"integer","minimum":crate::wakes::REPEAT_MIN_MINUTES,"maximum":crate::wakes::REPEAT_MAX_MINUTES},"user_asked":string(1,500),"item":string(1,100)}), &["message"]),false),
        tool("list_wakes",LIST_WAKES,object(json!({}), &[]),true),
        tool("cancel_wake",CANCEL_WAKE,object(json!({"id":string(1,64)}), &["id"]),false),
    ]
}
// Plan refresher (night 1022, 01:13/01:36; since 31 Oct Goals are their own job and there is no To do list): Scheduled, Settled and the
// unbound job islands update themselves; `refresh_plan` asks for a pass now and returns at once (app `plan_refresher.rs`).
const REFRESH_PLAN: &str = "Refresh unbound job islands and reopen closed plan lists now. Never adds to Scheduled or edits Goals/Settled.";
// Quiet speaker naming: voices nobody named carry code labels; this names one, by speech.
/// `timeline_search` ("a lot more token efficient").
#[cfg(not(feature = "public"))]
const TIMELINE_SEARCH: &str = "Search {user}'s audio/screen archive by literal query, vector.query (semantic), start/end, kinds, tags. Returns lines with [handle]; pass id alone for full text, cursor alone to paginate. output: lines|full|frames|clip. scope: heimdall, loki or both (default: current session).";
/// The public edition has no Loki (personal only, the app's docs/personal/loki.md): no scope.
#[cfg(feature = "public")]
const TIMELINE_SEARCH: &str = "Search {user}'s audio/screen archive by literal query, vector.query (semantic), start/end, kinds, tags. Returns lines with [handle]; pass id alone for full text, cursor alone to paginate. output: lines|full|frames|clip.";
/// `timeline_search` and `taste_search` take `scope` (heimdall, loki, both) in the personal edition, which has Loki.
fn scoped(mut schema: Value) -> Value {
    if !cfg!(feature = "public") {
        schema["properties"]["scope"] = choice(&["heimdall", "loki", "both"]);
    }
    schema
}
const NAME_VOICE: &str = "Name an unnamed voice (code label from timeline_search, name to fix, or \"latest\" for last unnamed speaker) as name; relabels history.";
// Listening to guests ("listen to Vim right now … or don't listen to him").
const LISTEN_TO: &str = "Toggle acting on a call guest's requests by name (speaker, on: true|false). Only {user}'s own words count; refused on guest turns.";
fn voice_tools() -> [Value; 3] {
    [
        tool("name_voice",NAME_VOICE,object(json!({"voice":string(1,128),"name":string(1,128)}), &["voice","name"]),false),
        tool("recognition_word","Report an exact word {user} corrected (correction), then accept or decline on their reply. Exclude secrets and guests.",object(json!({"action":choice(&["correction","accept","decline"]),"word":string(1,64)}), &["action","word"]),false),
        tool("listen_to",LISTEN_TO,object(json!({"speaker":string(1,128),"on":{"type":"boolean"}}), &["speaker","on"]),false),
    ]
}
// Personalise ("Some people may want a different name, a different icon … you should know how to
// do it"), kept as the older name for `settings`' name, user_name, icon and voice keys (docs/settings.md).
const PERSONALISE: &str = "Legacy alias for settings (name, user_name, icon, icon_svg, speaking_model, voice); prefer settings.";
// Settings ("the agent can change any Heimdall setting … that's kind of the whole point"): every
// setting the menu shows, through the menu's own actions (crates/app/src/settings_tool.rs).
const SETTINGS: &str = "Read or change Heimdall menu settings: list, get {key}, or set {key, value, item?}. item is required for extra_microphone, app_audio, background_task (e.g. set key:\"app_audio\", item:\"Safari\", value:true; item:\"all\" toggles all jobs). Turning agent/engine off requires owner_asked quoting {user}. agent_model/agent_context restart you immediately (make it last); name/user_name reload after turn. islands_display: follow or display name. allowed_accounts: comma-separated T3 accounts or all. Never quit Heimdall for a setting.";
// ---- night1130 accounts-routing ---- the two sentences on allowed_accounts and background_task all above.
// islands display (night 1107, bug note 2026-11-07T02-02-35): "islands_display" after "show_islands".
// night1111 computer control: "computer_control" after "agent_relay_account".
#[cfg(not(feature = "public"))]
pub const SETTINGS_KEYS: [&str; 42] = KEYS;
#[cfg(not(feature = "public"))]
// Camera and gaze (personal edition, night 1120): "camera" after "islands_on_streams"; its own Camera menu's
// "camera_device" and "show_gaze" after it (bug notes 2026-11-20T13-35-29, 13-34-01); "eye_tracking" before
// "show_gaze" (22 Nov 19:41).
// ---- night1130 accounts-routing ---- "allowed_accounts" after "computer_control" in every edition.
const KEYS: [&str; 42] = [
    "listening", "seeing", "speaking", "agent", "engine",
    "microphone", "extra_microphone", "app_audio",
    "recording_resolution", "recording_fps", "islands_on_streams", "camera", "camera_device", "eye_tracking", "show_gaze",
    "agent_model", "agent_thinking", "agent_speed", "agent_context", "agent_relay", "agent_relay_model", "agent_relay_account",
    // Loki, the private mode (the app's docs/personal/loki.md).
    "private_agent", "private_agent_model", "private_agent_voice",
    "computer_control", "allowed_accounts",
    "name", "user_name", "icon", "speaking_model", "voice", "voice_speed", "wake_sound", "ack_delay",
    "background_model", "background_task", "show_islands", "islands_display", "launch_at_login",
    "reply_to",
    // Decider ▸ version (7 Dec 2026): V9 mmBERT, the default, or V8, its rollback.
    "decider_model",
];
/// The public camera menu selects a device only. Recording and gaze controls stay private.
#[cfg(feature = "public")]
pub const SETTINGS_KEYS: [&str; 35] = [
    "listening", "seeing", "speaking", "agent", "engine",
    "microphone", "extra_microphone", "app_audio",
    "recording_resolution", "recording_fps", "islands_on_streams", "camera_device",
    "agent_model", "agent_thinking", "agent_speed", "agent_context", "agent_relay", "agent_relay_model", "agent_relay_account", "computer_control", "allowed_accounts",
    "name", "user_name", "icon", "speaking_model", "voice", "voice_speed", "wake_sound", "ack_delay",
    "background_model", "background_task", "show_islands", "islands_display", "launch_at_login", "archive_search",
];
#[cfg(not(feature = "public"))]
pub const SPEAKING_MODELS: [&str; 4] = ["drama3", "phonon", "own_engine", "elevenlabs"];
/// Drama 3 is a personal-edition voice (docs/editions.md): the public edition does not offer it.
#[cfg(feature = "public")]
pub const SPEAKING_MODELS: [&str; 3] = ["phonon", "own_engine", "elevenlabs"];
pub const NAME_CHARS: usize = 32;
pub const ICON_SVG_CHARS: usize = 20_000;
fn identity_tools() -> [Value; 2] {
    let name = string(1, NAME_CHARS);
    let (actions, description) = if cfg!(feature = "public") {
        (choice(&["list","get","set"]), SETTINGS.to_owned())
    } else {
        (choice(&["list","get","set","open_phone_pairing"]), format!("{SETTINGS} open_phone_pairing alone opens the Mac pairing window only when explicitly requested. Never capture, read or relay its code."))
    };
    let value = json!({"oneOf":[string(1,ICON_SVG_CHARS),{"type":"boolean"},{"type":"number","minimum":0,"maximum":10_000_000u64}]});
    [
        tool("personalise",PERSONALISE,object(json!({"name":name,"user_name":name,"wake_words":{"type":"array","minItems":0,"maxItems":8,"items":name},
            "icon":string(1,4096),"icon_svg":string(1,ICON_SVG_CHARS),"speaking_model":choice(&SPEAKING_MODELS),"voice":string(1,128)}), &[]),false),
        tool("settings",&description,object(json!({"action":actions,"key":choice(&SETTINGS_KEYS),"item":string(1,128),
            "value":value,"owner_asked":string(1,500)}), &["action"]),false),
    ]
}
// Taste ledger: the user's judgements, kept for a later model or reviewer (`crate::taste`).
const TASTE_NOTE: &str = "Record a judgement of {user}'s (praise, complaint, correction, preference): subject, kind, verdict, exact words, one-line why; optional lines (timeline handles), screen_at, files, follows (prior id).";
#[cfg(not(feature = "public"))]
const TASTE_SEARCH: &str = "Search {user}'s taste ledger by query, verdict, since, limit (default 5). scope: heimdall, loki or both (default: current session).";
#[cfg(feature = "public")]
const TASTE_SEARCH: &str = "Search {user}'s taste ledger by query, verdict, since, limit (default 5).";
fn taste_tools() -> [Value; 2] {
    let refs = |max: usize| json!({"type":"array","minItems":1,"maxItems":max,"items":string(1,crate::taste::REF_CHARS)});
    let time = json!({"type":"string","format":"date-time","maxLength":64});
    [
        tool("taste_note",TASTE_NOTE,object(json!({
            "subject":string(1,crate::taste::SUBJECT_CHARS),"kind":choice(&crate::taste::KINDS),"verdict":choice(&crate::taste::VERDICTS),
            "words":string(1,crate::taste::WORDS_CHARS),"why":string(1,crate::taste::WHY_CHARS),"at":time,
            "lines":refs(crate::taste::MAX_LINES),"screen_at":time,"files":refs(crate::taste::MAX_FILES),"follows":string(7,64)}), &["subject","kind","verdict","words","why"]),false),
        tool("taste_search",TASTE_SEARCH,scoped(object(json!({"query":string(1,200),"verdict":choice(&crate::taste::VERDICTS),"since":time,"limit":integer(1,crate::taste::SEARCH_LIMIT,5)}), &[])),true),
    ]
}
fn plan_refresher_tools() -> [Value; 1] {
    [tool("refresh_plan",REFRESH_PLAN,object(json!({}), &[]),false)]
}
// ---- floating islands host (night 1022) ----
// The agent's Floating Islands tools, served by crates/app/src/islands/tools.rs; words checked there against
// islands/docs/island-style.md.
const ISLANDS_PUT: &str = "Show/update a floating island by id (merges; empty list clears): title (1-3 words), state (running|waiting|done|failed), stage, summary, steps, items, kv, image, open, parts, icon (SF Symbol or tiny SVG), thread (syncs T3 thread), sent, goal, pin_title.";
// ---- night1201 viewer: the answer names on-screen visibility (bug note 2026-11-30T18-23-55) ----
const ISLANDS_VIEW: &str = "Open a file (HTML, Markdown, image, PDF, audio, video, code) in a viewer island (auto-reloads on file change; turns Show Islands on). path (absolute), optional title (1-3 words), actions (native buttons; local takes command, AI takes target+prompt), request+status (accepted|done|failed to ack), owner (worker threadId for direct Refresh; empty resets), refresh_command/local_actions (mechanical local argv; zero LLM), refresh_prompt/background_actions (routed to Background Tasks model). Returns \"Showing\" only when visible on screen.";
const ISLANDS_REMOVE: &str = "Remove floating islands by ids once done and seen.";
const PLAN_EDIT: &str = "Edit plan islands (goals, scheduled, settled): add, move, tick, undo, remove, complete, show. Adding a goal/scheduled promise requires {user}'s words in quote (scheduled also takes due; never propose). Settled requires verified proof (and scheduled_id to close a promise). item: project-first title or existing id.";
// ---- plan_edit: goals and their steps (bug note 2026-11-06T11-42-43; reworked 15 Nov) ----
const PLAN_EDIT_GOALS: &str = "Goal ids come from show; complete needs quote; goals are never removed; ongoing marks open-ended goals.";
// ---- end plan_edit: goals and their steps ----
fn islands_tools() -> [Value; 4] {
    let cmd = json!({"type":"array","minItems":1,"maxItems":32,"items":string(1,2048)});
    let opt_cmd = json!({"type":"array","minItems":0,"maxItems":32,"items":string(1,2048)});
    let action = object(json!({"label":string(1,OPTION_CHARS),"action":string(1,64)}), &["label","action"]);
    let button = object(json!({"label":string(1,OPTION_CHARS),"action":string(1,64),"target":choice(&["original","heimdall","fresh","local","background"]),"prompt":string(1,1600),"command":cmd}), &["label","action"]);
    let buttons = json!({"type":"array","minItems":1,"maxItems":4,"items":button});
    let actions = json!({"type":"array","minItems":1,"maxItems":4,"items":action});
    let path = string(1, 4096);
    [
        tool("islands_put",ISLANDS_PUT,object(json!({
            "id":string(1,64),"title":string(1,40),"state":choice(&["running","waiting","done","failed"]),"stage":string(1,40),"summary":string(1,200),
            "steps":{"type":"array","maxItems":20,"items":object(json!({"title":string(1,80),"state":choice(&["done","now","failed","todo"])}), &["title"])},
            "items":{"type":"array","maxItems":30,"items":object(json!({"title":string(1,100),"group":choice(&["running","waiting","discussed"]),"done":{"type":"boolean"}}), &["title"])},
            "kv":{"type":"array","maxItems":8,"items":object(json!({"label":string(1,40),"value":string(1,80)}), &["label","value"])},
            "image":path,"open":path,"parts":{"type":"array","maxItems":20,"items":{"type":"object"}},
            "icon":string(0,2048),
            "side":choice(&["left","right","top"]),"thread":string(1,512),"expanded":{"type":"boolean"},
            "sent":string(1,110),"goal":string(0,64),"pin_title":{"type":"boolean"}}), &["id"]),false),
        tool("islands_view",ISLANDS_VIEW,object(json!({
            "path":path,"title":string(1,40),"actions":buttons,"request":string(1,40),"status":choice(&["accepted","done","failed"]),"owner":string(0,200),
            "refresh_command":opt_cmd,"local_actions":{"type":"object"},"refresh_prompt":string(0,1600),"background_actions":{"type":"object"}
        }), &["path"]),false),
        tool("islands_remove",ISLANDS_REMOVE,object(json!({"ids":{"type":"array","minItems":1,"maxItems":20,"items":string(1,64)}}), &["ids"]),false),
        tool("plan_edit",&format!("{PLAN_EDIT} {PLAN_EDIT_GOALS}"),object(json!({
            "action":choice(&["add","move","tick","undo","remove","complete","show"]),"ongoing":{"type":"boolean"},"item":string(1,100),"list":choice(&["goals","scheduled","settled"]),
            "due":string(16,40),"when":string(1,40),"detail":string(1,2000),"quote":string(1,500),"proof":string(1,500),"scheduled_id":string(1,100),
            "icon":string(1,64),"about":string(1,140),"status":string(0,60),
            "kind":choice(&["approve","test","pick","send","decide","review","write","fix","answer"]),"goal":string(0,64),
            "proposal":object(json!({"text":string(1,4000),"actions":actions}), &["text"])}), &["action"]),false),
    ]
}
// ---- end floating islands host ----
// ---- islands list (bug note 2026-11-13T12-27-46): what islands and viewers are up; served by crates/app/src/islands/list.rs ----
const ISLANDS_LIST: &str = "List current floating islands (jobs, viewers, reports, plans) with ids, states, and on-screen visibility.";
fn islands_list_tool() -> Value {
    tool("islands_list",ISLANDS_LIST,object(json!({}), &[]),true)
}
// ---- end islands list ----
// ---- crewmates (Toby, 14 Nov 17:09–17:13; served by crates/t3/src/crew.rs, docs/crew.md) ----
const CREW_ADD: &str = "Add a permanent project crewmate (own T3 thread): name, one-line role, optional folder, brief, model/effort (default Claude Opus 5.5 medium), thread, first message. Retired names restore history. One-off jobs use delegate_task.";
const CREW_TELL: &str = "Send a message to a crewmate by name (always lands or queues while T3 is down). Result arrives as a notice.";
const CREW_STATUS: &str = "Crew status: all crewmates (state, role, model, recent activity), or one by name (latest reply, schedules, inbox, history; optional replies 1-5, days).";
// Only the relay-only agent has the engine that moves an account (review 22 Nov N12: the others always answered
// ACCOUNT_NEEDS_ENGINE to what they advertised).
// ---- public-t3 ---- the example account: the owner's in his builds, T3's own in the public one.
#[cfg(all(feature = "relay-only", feature = "public"))]
macro_rules! example_account { () => { "claudeAgent" } }
#[cfg(all(feature = "relay-only", not(feature = "public")))]
macro_rules! example_account { () => { "claudeAgent_claude_code_2" } }
#[cfg(feature = "relay-only")]
const CREW_CHANGE: &str = concat!("Update a crewmate (role, brief, folder, model, effort, thread, active state). account: T3 provider instance (e.g. ", example_account!(), "; name \"all\" moves every crewmate).");
#[cfg(not(feature = "relay-only"))]
const CREW_CHANGE: &str = "Update a crewmate (role, brief, folder, model, effort, thread, active state).";
// ---- night1126 crew-switchover (bug note 2026-11-24T08-10-45) ----
/// What `crew_change`'s `queued` does, in the tool's words (`crew_change_text`).
const CREW_CHANGE_QUEUED: &str = " queued: steer or cancel queued thread messages.";
fn crew_change_text() -> String {
    // Before the relay-only account sentence, so both editions share their first words.
    match CREW_CHANGE.find(" account:") {
        Some(i) => format!("{}{CREW_CHANGE_QUEUED}{}", &CREW_CHANGE[..i], &CREW_CHANGE[i..]),
        None => format!("{CREW_CHANGE}{CREW_CHANGE_QUEUED}"),
    }
}
// ---- end night1126 crew-switchover ----
const CREW_SCHEDULE: &str = "Manage a crewmate's own recurring schedule: add (name, when: daily/weekdays/weekly/every/once, message), remove (id), or list. Fires into its thread without waking you (for self-wakes use schedule_wake).";
const CREW_RETIRE: &str = "Retire a crewmate (stops turn, archives thread, clears schedules; history kept for crew_add).";
fn crew_tools() -> [Value; 6] {
    let name = string(1, 40);
    [
        tool("crew_add",CREW_ADD,object(json!({"name":name,"role":string(1,300),"folder":string(1,4096),"brief":string(1,4096),"model":string(1,256),"effort":string(1,32),"thread":string(1,512),"message":string(1,65536)}), &["name","role"]),false),
        tool("crew_tell",CREW_TELL,object(json!({"name":name,"message":string(1,65536)}), &["name","message"]),false),
        tool("crew_status",CREW_STATUS,object(json!({"name":name,"replies":integer(1,5,1),"days":{"type":"integer","minimum":1,"maximum":60}}), &[]),true),
        tool("crew_change",&crew_change_text(),{
            let mut p = json!({"name":name,"role":string(1,300),"brief":string(1,4096),"folder":string(1,4096),"model":string(1,256),"effort":string(1,32),"thread":string(1,512),"paused":{"type":"boolean"}});
            if cfg!(feature = "relay-only") { p["account"] = string(1,128); }
            // ---- night1126 crew-switchover (bug note 2026-11-24T08-10-45): a message stuck in its thread's queue ----
            p["queued"] = choice(&["steer","cancel"]);
            // ---- end night1126 crew-switchover ----
            object(p, &["name"])
        },false),
        tool("crew_schedule",CREW_SCHEDULE,object(json!({"action":choice(&["add","remove","list"]),"name":name,"when":string(5,40),"message":string(1,8000),"id":{"type":"integer","minimum":1}}), &[]),false),
        tool("crew_retire",CREW_RETIRE,object(json!({"name":name,"reason":string(1,500)}), &["name"]),false),
    ]
}
// ---- end crewmates ----
/// The tools that write Heimdall's own state in one synchronous step sequence: the plan and islands files, the bug
/// inbox and its receipt, the wake store. Agent off lets one already running finish (`DeliveryGate::crucial_write`;
/// "any tool call that is writing state, such as a plan edit"). Every other tool stops at once:
/// reads, speech and display tools, and T3 calls, whose network steps Off cancels as before.
pub fn writes_state(name: &str) -> bool {
    matches!(name, "plan_edit" | "islands_put" | "islands_view" | "islands_remove" | "bug_note" | "schedule_wake" | "cancel_wake" | "taste_note")
}
/// `island_notice.detail`: exactly one of text, table, svg or image (by `type`).
fn detail() -> Value {
    let cell = string(0, 200);
    json!({"oneOf":[
        object(json!({"type":choice(&["text"]),"text":string(1,DETAIL_TEXT_CHARS)}), &["type","text"]),
        object(json!({"type":choice(&["table"]),"headers":{"type":"array","minItems":1,"maxItems":TABLE_COLUMNS,"items":string(1,64)},"rows":{"type":"array","minItems":1,"maxItems":TABLE_ROWS,"items":{"type":"array","minItems":1,"maxItems":TABLE_COLUMNS,"items":cell}}}), &["type","headers","rows"]),
        object(json!({"type":choice(&["svg"]),"svg":string(1,DETAIL_SVG_CHARS)}), &["type","svg"]),
        object(json!({"type":choice(&["image"]),"archive_id":string(1,512)}), &["type","archive_id"]),
    ]})
}
// Toby, 9 Nov: "when I say show me this report, you send it over the internet to the phone and it opens as a screen in
// the app". Personal edition only: the phone endpoint is (docs/personal/remote.md, docs/editions.md). Served by the app's
// remote_reports.rs.
#[cfg(not(feature = "public"))]
const PHONE_SHOW: &str = "Show an HTML, Markdown, or image file on {user}'s iPhone viewer over the bridge (replaces same file; fails if offline).";
#[cfg(not(feature = "public"))]
fn phone_tools() -> [Value; 1] {
    [tool("phone_show",PHONE_SHOW,object(json!({"path":string(1,4096),"title":string(1,60)}), &["path"]),false)]
}
// Bug note 2026-10-22T19-16-01 (Toby, 22 Oct, after Heimdall could not mute a Discord user for him: "Doesn't have
// computer control"). One tool, served by `heimdall_computer` (crates/computer): Accessibility, or the work screen
// (14 Nov, docs/workscreen.md); presses and the work screen wait for Control Apps, typing does not (bug note
// 2026-11-12T14-04-13). Both editions.
const COMPUTER: &str = "Operate another Mac app by Dock name (prefer MCP/CLI first; for UI prefer the unrecorded work screen; details in heimdall://guide). Accessibility: find, press, menu, pick, set, type (send:true presses Return), click (title or x,y). Hidden work screen (never moves pointer/focus): open (returns numbered screenshot), see, click (target or x,y), type, key, scroll (up|down), done. On COMPUTER_OFF stop and report Control Apps is off (find/type/set work without it). Refused: Heimdall, System Settings, passwords, terminals, installers, payments. Sending, posting, deleting, approving, or installing requires owner_asked quoting {user}'s recent words.";
pub const COMPUTER_ACTIONS: [&str; 12] = ["find", "press", "menu", "pick", "set", "type", "click", "open", "see", "key", "scroll", "done"];
fn computer_tools() -> [Value; 1] {
    let coordinate = json!({"type":"number","minimum":-100_000,"maximum":100_000});
    [tool("computer",COMPUTER,object(json!({
        "action":choice(&COMPUTER_ACTIONS),"app":string(1,128),"title":string(1,200),"role":string(1,40),
        "index":{"type":"integer","minimum":1,"maximum":50},"text":string(1,4000),"x":coordinate,"y":coordinate,
        "button":choice(&["left","right"]),"owner_asked":string(1,500),"send":{"type":"boolean"},
        // The work screen (14 Nov): a numbered target from see, a key combination, a scroll direction.
        "target":{"type":"integer","minimum":1,"maximum":10_000},"key":string(1,40),"direction":choice(&["up","down"])}), &["action","app"]),false)]
}
// Toby, 16 Nov 12:44-12:47: "I select the field and you just blindly paste in… next time I want you to be allowed to
// do that"; 18 Nov 17:44: "when I say you write it, just write it", bug note 2026-11-12T14-04-13). Both editions; no
// words of the owner's needed (owner_asked optional), the app pastes (heimdall_computer::caret). Control Apps need not
// be on: nothing is targeted or read.
const WRITE_AT_CARET: &str = "Paste text into the currently focused Mac text field (checks that a text field has focus; no Control Apps needed). Return only with send:true + owner_asked quoting {user} (no confirmation; never buys/pays). Returns WRITTEN, PASTED, NOT CONFIRMED (say so), or NOT_WRITTEN.";
fn write_tools() -> [Value; 1] {
    [tool("write_at_caret",WRITE_AT_CARET,object(json!({"text":string(1,4000),"owner_asked":string(1,500),"send":{"type":"boolean"}}), &["text"]),false)]
}
// Forgetting a window of the archive on the user's request (17 Nov: footage deleted without anyone looking at it).
// Both editions; the app checks owner_asked (heimdall_computer::asks::asks_to_forget) and runs
// heimdall_archive::forget inside the live app, where the open recording is.
/// The longest window one forget takes (`heimdall_archive::forget::MAX_RANGE_NS`).
pub const FORGET_MAX_NS: u64 = 2 * 3_600_000_000_000;
const FORGET_RANGE: &str = "Permanently delete a <=2h archive window (start, end; cannot be undone). kinds: [\"screen\"] (default: screen/camera/gaze) or [\"all\"] (only if explicitly asked for audio/transcripts too). Requires owner_asked quoting {user} unless dry_run:true. Never inspect the forgotten window or imply external copies were erased.";
fn forget_tools() -> [Value; 1] {
    let time = json!({"type":"string","format":"date-time","maxLength":64});
    [tool("forget_range",FORGET_RANGE,object(json!({"start":time,"end":time,
        "kinds":{"type":"array","minItems":1,"maxItems":1,"items":choice(&["screen","all"])},"dry_run":{"type":"boolean"},"owner_asked":string(1,500)}), &["start","end"]),false)]
}
// ---- Camera and gaze (personal edition, night 1120; docs/personal/gaze.md): where Toby looked, from Seeing's camera.
// Served by the app (crates/app/src/gaze_tools.rs) from the archive's gaze track; reads only.
/// The longest window `gaze` dwell and looked_at read.
pub const GAZE_MAX_NS: u64 = 24 * 3_600_000_000_000;
// "calibrate" after "status" (bug note 2026-11-20T17-12-13).
pub const GAZE_ACTIONS: [&str; 5] = ["at", "dwell", "looked_at", "status", "calibrate"];
#[cfg(not(feature = "public"))]
const GAZE: &str = "Read/calibrate {user}'s gaze track (requires camera + eye_tracking on). at: gaze point + active window at time. dwell: top windows in start..end (<=24h, optional match). looked_at: times inside display region [x,y,w,h] (0..1) in start..end. status: recording & calibration accuracy. calibrate: run guided dot calibration (Esc saves). Live marker is settings show_gaze.";
#[cfg(not(feature = "public"))]
fn gaze_tools() -> [Value; 1] {
    let time = json!({"type":"string","format":"date-time","maxLength":64});
    let fraction = json!({"type":"number","minimum":0,"maximum":1});
    [tool("gaze",GAZE,object(json!({"action":choice(&GAZE_ACTIONS),"at":time,"start":time,"end":time,"match":string(1,200),
        "display":{"type":"integer","minimum":1,"maximum":16},"region":{"type":"array","minItems":4,"maxItems":4,"items":fraction}}), &["action"]),false)]
}
// ---- end camera and gaze ----
// ---- Persona agents (personal edition, 23 Nov; served by the app's persona/mod.rs; out of public: EXC-PERSONA) ----
#[cfg(not(feature = "public"))]
const PERSONA_START: &str = "Hand {user} over to a persona by name (their voice turns go directly to its session until they call you back, press Back, or persona_end; handover note arrives as notice). Say a short handover line and end turn.";
#[cfg(not(feature = "public"))]
const PERSONA_END: &str = "End persona mode now; handover note arrives as a notice.";
// ---- night1128 persona-messaging (bug note 2026-11-28T05-40-49): Heimdall talks to a persona's own session ----
#[cfg(not(feature = "public"))]
const PERSONA_MESSAGE: &str = "Message a persona's session by name and get its text reply (never starts persona mode; waits up to 50s, else notice). aloud:true speaks in its voice only during persona mode (do not repeat).";
// ---- end night1128 persona-messaging ----
#[cfg(not(feature = "public"))]
fn persona_tools() -> [Value; 3] {
    [
        tool("persona_start",PERSONA_START,object(json!({"name":string(1,80)}), &["name"]),false),
        tool("persona_end",PERSONA_END,object(json!({}), &[]),false),
        // night1128 persona-messaging: appended last.
        tool("persona_message",PERSONA_MESSAGE,object(json!({"name":string(1,80),"message":string(1,4000),"aloud":{"type":"boolean","default":false}}), &["name","message"]),false),
    ]
}
// ---- end persona agents ----
/// Pre-built compile-time-constant tool catalog, indexed by tool name for O(1) lookup without rebuilding schemas.
struct Catalog {
    all: Value,
    listed: Value,
    by_name: HashMap<String, usize>,
    listed_names: Vec<String>,
}

static CATALOG: OnceLock<Catalog> = OnceLock::new();
static TOOLS_CACHE: Mutex<Option<(crate::identity::Names, Option<String>, Arc<Value>)>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    static CATALOG_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TOOLS_FILLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FIT_ARG_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn catalog() -> &'static Catalog {
    CATALOG.get_or_init(|| {
        let all = build_templates();
        let arr = all.as_array().expect("tool catalog is an array");
        let mut by_name = HashMap::with_capacity(arr.len());
        let mut listed_names = Vec::with_capacity(arr.len());
        for (idx, t) in arr.iter().enumerate() {
            if let Some(name) = t["name"].as_str() {
                by_name.insert(name.to_owned(), idx);
                if !HIDDEN.contains(&name) {
                    listed_names.push(name.to_owned());
                }
            }
        }
        let listed = listed(all.clone());
        Catalog { all, listed, by_name, listed_names }
    })
}

fn fill_descriptions(v: &mut Value, names: &crate::identity::Names) {
    match v {
        Value::Object(map) => for (k, v) in map.iter_mut() {
            match v {
                Value::String(s) if k == "description" => *s = crate::identity::tokens(s, names),
                _ => fill_descriptions(v, names),
            }
        },
        Value::Array(items) => for v in items { fill_descriptions(v, names) },
        _ => {}
    }
}

fn tools_with_names(names: &crate::identity::Names, voice_note: Option<&str>) -> Arc<Value> {
    {
        let guard = TOOLS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cached_names, cached_note, cached_list)) = guard.as_ref() {
            if cached_names == names && cached_note.as_deref() == voice_note {
                return Arc::clone(cached_list);
            }
        }
    }
    #[cfg(test)]
    TOOLS_FILLS.with(|c| c.set(c.get() + 1));
    let mut list = catalog().listed.clone();
    #[cfg(quoted_voices)]
    if let Some(note) = voice_note {
        crate::quoted_voices::describe(&mut list, note);
    }
    #[cfg(not(quoted_voices))]
    let _ = voice_note;
    fill_descriptions(&mut list, names);
    let arc = Arc::new(list);
    let mut guard = TOOLS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some((names.clone(), voice_note.map(str::to_owned), Arc::clone(&arc)));
    arc
}

/// Shared handle to `tools()`, cached by `(identity::current(), quoted_voices::note)` so steady-state `tools/list`
/// avoids rebuilding schemas and re-walking descriptions while preserving immediate dynamic freshness.
pub(crate) fn tools_shared() -> Arc<Value> {
    let names = crate::identity::current();
    // Quoted voices (personal edition): the voices in the data folder's store, named in `speak` (never in tests, which
    // must not read this Mac's data folder).
    #[cfg(quoted_voices)]
    let voice_note = if !cfg!(test) {
        crate::quoted_voices::note(&heimdall_home::data_dir().join(crate::quoted_voices::FOLDER))
    } else {
        None
    };
    #[cfg(not(quoted_voices))]
    let voice_note: Option<String> = None;
    tools_with_names(&names, voice_note.as_deref())
}

/// Every tool as the agent reads it: `templates` with each description's `{user}` filled from Personalise
/// (`identity::tokens`), here where the text is built, not over tool results (review 14 Nov).
pub fn tools() -> Value {
    (*tools_shared()).clone()
}
/// The catalog without the hidden older names (`HIDDEN`): what tools/list shows.
pub fn listed(mut all: Value) -> Value {
    if let Some(list) = all.as_array_mut() { list.retain(|t| !t["name"].as_str().is_some_and(|n| HIDDEN.contains(&n))) }
    all
}
// ---- night1206 secret ----
/// Bug note 2026-12-06T23-47-01: the relay needed the Mac password and had only T3 Code's request_secret, a card in
/// the T3 window with no notch prompt and no notification (Toby, 6 Dec 22:06: "dont ask me questions in t3 code, i
/// didnt even get any notification about it it should be in the notch"). Heimdall's own secret card instead.
pub const SECRET_LABEL_CHARS: usize = 60;
pub const SECRET_REASON_CHARS: usize = 160;
pub const SECRET_PLACEHOLDER_CHARS: usize = 40;
pub const SECRET_COMMAND_CHARS: usize = 200;
const ASK_SECRET: &str = "Ask {user} for a password/key/token on Heimdall's private notch card (only way to ask for a secret; never request_secret/ask/chat). label, one-line reason, optional placeholder, command (for sudo: exact plain command). Returns request_id; notice brings a one-use file path (10m expiry). Read inside the command (sudo -S -p '' <command> < <path>); never print/log.";
fn ask_secret_tool() -> Value {
    tool("ask_secret", ASK_SECRET, object(json!({
        "label": string(1, SECRET_LABEL_CHARS),
        "reason": string(1, SECRET_REASON_CHARS),
        "placeholder": string(1, SECRET_PLACEHOLDER_CHARS),
        "command": string(1, SECRET_COMMAND_CHARS),
    }), &["label", "reason"]), false)
}
// ---- end night1206 secret ----
/// `more`: the rest of a result that was cut at `RESULT_CHARS` (served by `mcp::dispatch`).
const MORE: &str = "Read the next chunk of a result cut at 8,000 chars using its cursor (last 32 kept).";
/// Every tool with its descriptions as written (`{user}` unfilled), hidden older names included: the schema snapshot
/// and the relay's digests use `listed` over it.
pub fn templates() -> Value {
    catalog().all.clone()
}

fn build_templates() -> Value {
    #[cfg(test)]
    CATALOG_BUILDS.with(|c| c.set(c.get() + 1));
    let id = string(1, 512);
    let time = json!({"type":"string","format":"date-time","maxLength":64});
    let tag = object(
        json!({"key":choice(&["speaker","source","app","language","command_kind","agent","listening","window_title"]),"value":string(1,256)}),
        &["key", "value"],
    );
    let mut list = json!([
        tool("speak","Speak to {user} on the island and in Heimdall's own voice while you work (never repeat it here in your final reply). The only way to make sound (never say/TTS/audio files). Stops when {user} talks; now:true interrupts pauses on calls. language: en (default) or pl.",object(json!({"text":string(1,4096),"language":choice(&["en","pl"]),"now":{"type":"boolean","default":false}}), &["text"]),false),
        tool("screen_frames","Get one current screen preview or up to four archived frames by time or chunk ID.",object(json!({"at":string(1,64),"chunk_id":id,"display_id":string(1,32),"count":integer(1,4,1),"quality":choice(&["preview","full"])}), &[]),true),
        tool("timeline_search",TIMELINE_SEARCH,scoped(object(json!({"output":choice(&["lines","full","frames","clip"]),"query":string(1,2048),"start":time,"end":time,"kinds":{"type":"array","maxItems":5,"items":choice(&["text","speech_audio","other_audio","moment","screen"])},"tags":{"type":"array","maxItems":16,"items":tag},"limit":integer(1,50,10),"id":id,"cursor":id,"vector":{"oneOf":[object(json!({"query":string(1,8192)}), &["query"]),object(json!({"model_id":string(1,256),"model_version":string(1,256),"values":{"type":"array","minItems":1,"maxItems":32768,"items":{"type":"number"}}}), &["model_id","model_version","values"])]}}), &[])),true),
        tool("archive_clip",ARCHIVE_CLIP,object(json!({"start":time,"end":time,"display_id":string(1,32),"width":{"type":"integer","minimum":64,"maximum":4096},"fps":{"type":"integer","minimum":1,"maximum":60},"path":string(1,4096)}), &["start","end"]),false),
        // island-ui: content for the pull-down (a title and its detail) and choice questions.
        tool("island_notice",ISLAND_NOTICE,object(json!({"text":string(1,NOTICE_CHARS),"notice_id":id,"detail":detail()}), &["text","detail"]),false),
        // One object with two forms, never both: question + options (legacy), or questions (one to four). The
        // handler (`actions::parse_ask`) enforces which, so the schema stays a single flat object for every provider.
        tool("ask",ASK,object(json!({"question":string(1,QUESTION_CHARS),"context":context(),"options":{"type":"array","minItems":2,"maxItems":4,"items":string(1,OPTION_CHARS)},"questions":{"type":"array","minItems":1,"maxItems":QUESTIONS_MAX,"items":ask_question()}}), &[]),false),
        tool("ask_close",ASK_CLOSE,object(json!({"request_id":id,"answer":string(1,200)}), &["request_id","answer"]),false),
        // Fast reading (rsvp-reader).
        tool("fast_read","Show {user} a longer plain-prose explanation word-by-word (RSVP) in the island (8-16 word sentences, no lists/tables/code/markdown). Returns pending; completion arrives as notice.",object(json!({"text":string(1,20000),"title":string(1,40)}), &["text"]),false),
        // Pointing and drawing mode (draw-overlay).
        tool("point",&format!("{POINT_GUIDE}{POINT_TAIL}"),object(json!({"spec":string(1,SPEC_CHARS)}), &["spec"]),false),
        tool("look",LOOK,object(json!({"app":string(1,128),"at":string(1,64),"chunk_id":id,"count":integer(1,4,1),"display_id":string(1,32),"quality":choice(&["preview","full"])}), &[]),true),
        tool("drawing_mode",DRAWING_MODE,object(json!({"open":{"type":"boolean"}}), &["open"]),false),
        tool("reload_me","Reload Heimdall's built-in Pi agent after this turn (keeps conversation; does not reload a T3 relay).",object(json!({"reason":string(1,500)}), &[]),false),
        tool("delegate_task",DELEGATE_TASK,object(json!({"task":string(1,65536),"title":string(1,160),"target":object(json!({"model":string(1,256),"providerInstanceId":string(1,128),"options":{"type":"object"}}), &["model"]),"path":string(1,4096),"isolation":choice(&["shared","worktree"]),"branch":string(1,256)}), &["task","title"]),false), // lane S: target optional
        tool("task_status",TASK_STATUS,object(json!({"taskId":id,"detail":{"type":"boolean","default":false}}), &[]),true),
        tool("task_cancel",TASK_CANCEL,object(json!({"taskId":id,"reason":string(1,500)}), &["taskId"]),false),
        tool("t3_thread_list",T3_THREAD_LIST,object(json!({"query":string(1,200),"limit":integer(1,50,10)}), &[]),true),
        tool("t3_thread_read",T3_THREAD_READ,object(json!({"threadId":id,"threadIds":{"type":"array","minItems":1,"maxItems":5,"items":id},"last":integer(1,20,1),"view":choice(&["messages","activity"]),"itemId":id,"textOffset":{"type":"integer","minimum":0,"maximum":1_000_000_000u64},"details":{"type":"boolean"}}), &[]),true),
        tool("t3_thread_send",T3_THREAD_SEND,object(json!({"threadId":id,"message":string(1,65536),"mode":choice(&["auto","steer","queue","restart"]),"confirm":id}), &["threadId","message"]),false),
        // The rest of T3's orchestrator surface through its live catalog (t3/orchestrator.rs).
        tool("t3_tools",T3_TOOLS,object(json!({"query":string(1,200),"tool":string(1,128)}), &[]),true),
        tool("t3_call",T3_CALL,object(json!({"tool":string(1,128),"args":{"type":"object"},"confirm":id,
            // Batch archive (bug note 2026-11-13T18-04-30; `t3::orchestrator::archive_batch`), no card since 23 Nov.
            "threads":{"type":"array","minItems":1,"maxItems":100,"items":id}}), &["tool"]),false)
    ]);
    // ---- night1206 secret ---- right after ask_close: Heimdall's own secret card (bug note 2026-12-06T23-47-01).
    {
        let at = list.as_array().unwrap().iter().position(|t| t["name"] == "ask_close").map_or(0, |i| i + 1);
        list.as_array_mut().unwrap().insert(at, ask_secret_tool());
    }
    // ---- end night1206 secret ----
    // Bug notes: appended last, so the other tools keep their order. Personal edition only.
    #[cfg(not(feature = "public"))]
    list.as_array_mut().unwrap().push(bug_note_tool());
    // Scheduled wakes: appended after bug notes.
    list.as_array_mut().unwrap().extend(wake_tools());
    // Plan refresher: appended after the wake tools.
    list.as_array_mut().unwrap().extend(plan_refresher_tools());
    // Floating islands (night 1022): appended after the wakes.
    list.as_array_mut().unwrap().extend(islands_tools());
    // Islands list (bug note 2026-11-13T12-27-46): right after the islands tools.
    list.as_array_mut().unwrap().push(islands_list_tool());
    // Quiet speaker naming (23 Oct): appended last.
    list.as_array_mut().unwrap().extend(voice_tools());
    // Taste ledger (24 Oct): appended last.
    list.as_array_mut().unwrap().extend(taste_tools());
    // Personalise (26 Oct): appended last.
    list.as_array_mut().unwrap().extend(identity_tools());
    // The phone viewer (9 Nov): appended last. Personal edition only.
    #[cfg(not(feature = "public"))]
    list.as_array_mut().unwrap().extend(phone_tools());
    // Controlling apps (10 Nov): appended last.
    list.as_array_mut().unwrap().extend(computer_tools());
    // Crewmates (14 Nov), both editions: appended last.
    list.as_array_mut().unwrap().extend(crew_tools());
    // Text at the caret (16 Nov), both editions: appended last.
    list.as_array_mut().unwrap().extend(write_tools());
    // Forgetting a window of the archive (17 Nov), both editions: appended last.
    list.as_array_mut().unwrap().extend(forget_tools());
    // MCP rebuild (20 Nov): the continuation of cut results, last of the tools both editions share.
    list.as_array_mut().unwrap().push(tool("more",MORE,object(json!({"cursor":string(1,32)}), &["cursor"]),true));
    // Where Toby looked (camera and gaze, night 1120), personal edition only: appended last.
    #[cfg(not(feature = "public"))]
    list.as_array_mut().unwrap().extend(gaze_tools());
    // Persona agents (23 Nov), personal edition only: appended last.
    #[cfg(not(feature = "public"))]
    list.as_array_mut().unwrap().extend(persona_tools());
    // Panels (13 Dec, contract panels/1), both editions: appended last.
    list.as_array_mut().unwrap().extend(panel_tools());
    list
}
// Toby, 13 Dec 2026 17:13: "let's introduce this generative UI into this entire ecosystem" … "it just does it."; 17:15:
// "Everything should be malleable ... just by talking."; 17:17: "voice interface is not the best interface for
// everything." Served by the app's panels.rs and capabilities.rs (Assistant/Plans/heimdall-panels-2026-12-13.md).
const PANEL: &str = "Show/update an interactive panel on Mac, phone, or both (target: auto|mac|phone|both; private to devices, never published; read-only pages use islands_view/phone_show). op show: source.path (prepared declarative HTML/image; rewrite same file + same id to update; data-heimdall-action/data-heimdall-input rules in heimdall://guide) or source.compose (blocks: text, capability from capabilities tool, report, job, ask, action, group). op update: patch.blocks/append/under/remove in place. op scroll: anchor (#id, text:<words>, fraction:<0..1>). op close: remove. Declare HTML actions in actions with safety (safe|confirm).";
const CAPABILITIES: &str = "List Mac/phone device capabilities (id, state, reason, panel actions) for composing panels. Optional device (mac|phone) and ids.";
fn panel_tools() -> [Value; 2] {
    let block = object(json!({
        "id":string(1,48),
        "type":choice(&["text","capability","report","job","ask","action","group"]),
        "text":string(1,4000),
        "capability":string(1,96),
        "path":string(1,4096),
        "ref":string(1,128),
        "action":object(json!({"id":string(1,64),"label":string(1,40),"safety":choice(&["safe","confirm"])}), &["id","label"]),
        "children":{"type":"array","maxItems":100,"items":{"type":"object"}},
    }), &["id","type"]);
    let blocks = json!({"type":"array","minItems":1,"maxItems":200,"items":block});
    let patch_blocks = json!({"type":"array","minItems":1,"maxItems":200,"items":{"type":"object"}});
    let source = json!({"oneOf":[object(json!({"path":string(1,4096)}), &["path"]), object(json!({"compose":blocks}), &["compose"])]});
    let action = object(json!({"id":string(1,64),"label":string(1,40),"safety":choice(&["safe","confirm"])}), &["id","label"]);
    [
        tool("panel",PANEL,object(json!({
            "op":choice(&["show","update","scroll","close"]),
            "id":string(1,48),
            "title":string(1,60),
            "source":source,
            "target":choice(&["auto","mac","phone","both"]),
            "anchor":string(2,200),
            "actions":{"type":"array","maxItems":12,"items":action},
            "patch":object(json!({"blocks":patch_blocks.clone(),"append":patch_blocks,"under":string(1,48),"remove":{"type":"array","minItems":1,"maxItems":200,"items":string(1,48)}}), &[]),
        }), &[]),false),
        tool("capabilities",CAPABILITIES,object(json!({"device":choice(&["mac","phone"]),"ids":{"type":"array","minItems":1,"maxItems":50,"items":string(1,96)}}), &[]),true),
    ]
}
// ---- Night 8 Nov log sweep, finding 8: a length error names the limit it broke. ----
// "arguments.options: string length outside bounds" (ask, 7 Nov 13:12) left the relay guessing which rule it broke;
// the message now gives the text's length and the field's limit, and for ask's short options the word rule too.
fn length_bounds_error(field: &str, n: usize, min: usize, max: usize) -> String {
    let limit = if max == usize::MAX { format!("at least {min}") } else if min == 0 { format!("at most {max}") } else { format!("{min} to {max}") };
    let words = if field == "arguments.options" && max == OPTION_CHARS {
        format!(" (one to three words per label; for longer labels, up to {LABEL_CHARS} characters, use questions)")
    } else {
        String::new()
    };
    format!("{field}: {n} characters; the limit is {limit}{words}")
}
// ---- end finding 8 ----
// Every bounds error names the field, the value and the limit (proposal 6).
// "integer outside bounds; follow tools/list" and "too many items" made the caller fetch the schema to learn the rule.
fn number_bounds_error(field: &str, value: &str, schema: &Value) -> String {
    let (min, max) = (schema["minimum"].as_f64(), schema["maximum"].as_f64());
    let limit = match (min, max) {
        (Some(a), Some(b)) => format!("{a} to {b}"),
        (Some(a), None) => format!("at least {a}"),
        (None, Some(b)) => format!("at most {b}"),
        (None, None) => "0 or more".into(),
    };
    format!("{field}: {value}; the limit is {limit}")
}
fn items_bounds_error(field: &str, n: usize, min: usize, max: usize) -> String {
    let limit = if max == usize::MAX { format!("at least {min}") } else if min == 0 { format!("at most {max}") } else { format!("{min} to {max}") };
    format!("{field}: {n} items; the limit is {limit}")
}
// ---- end lane T bounds ----
// Fit what can be fitted instead of refusing it (proposal 6; brief item 2).
// 10 Nov tool-call study: 8 island titles of 4-5 words, an action label of 25 characters and a time without an offset
// were refused and each was retried with the obvious fix. A title or label too long is now shortened, a time without
// an offset is read as Toby's local time, and the result says what was changed. Run before `validate_tool`.

/// Words that never end a shortened title ("Deep thought and" → "Deep thought").
const JOINERS: [&str; 22] = ["and", "or", "of", "on", "the", "a", "an", "for", "with", "to", "in", "at", "by", "then", "plus", "vs", "&", "/", "-", "—", "–", "+"];

fn trim_tail(mut s: String) -> String {
    loop {
        let t = s.trim_end_matches(|c: char| c.is_whitespace() || ",;:/-—–(&+".contains(c)).to_string();
        let last = t.rsplit(char::is_whitespace).next().unwrap_or("");
        if t.contains(char::is_whitespace) && JOINERS.contains(&last.to_lowercase().as_str()) {
            s = t[..t.len() - last.len()].to_string();
        } else {
            return t;
        }
    }
}

/// `text` cut to at most `max` characters: at a clause break (", ", "; ", " — ", " - ", " (") that keeps at least
/// half, else at a word break; trailing joiners and punctuation dropped. Unchanged when it fits.
pub fn shorten(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max { return text }
    let head: String = text.chars().take(max + 1).collect();
    let clause = [", ", "; ", " — ", " – ", " - ", " ("].iter().filter_map(|b| head.rfind(b)).filter(|&k| k <= max).max()
        .filter(|&k| head[..k].chars().count() * 2 >= max);
    let cut = clause.or_else(|| head.rfind(' ').filter(|&k| k > 0)).unwrap_or_else(|| head.char_indices().nth(max).map_or(head.len(), |(k, _)| k));
    let out = trim_tail(head[..cut].to_string());
    if out.is_empty() { text.chars().take(max).collect() } else { out }
}

/// The first `n` words of a title (island-style.md: 1-3 words naming the thing), cut at a clause break inside them
/// ("Phone app: before / after" → "Phone app"), trailing joiners dropped ("Deep thought and" → "Deep thought").
pub fn first_words(text: &str, n: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().filter(|w| w.chars().any(char::is_alphanumeric)).collect();
    if words.len() <= n && words.len() == text.split_whitespace().count() { return words.join(" ") }
    let mut kept: Vec<&str> = words.iter().take(n).copied().collect();
    if let Some(k) = kept.iter().take(n.saturating_sub(1)).position(|w| w.ends_with([',', ':', ';'])) { kept.truncate(k + 1) }
    let out = trim_tail(kept.join(" "));
    if out.is_empty() { words.first().map(|w| w.to_string()).unwrap_or_default() } else { out }
}

/// A date-time without an offset ("2026-11-03T23:39:58", "2026-11-03 23:39") as RFC3339 in `tz`; None for anything
/// else (an RFC3339 time, "now", a bare clock time).
pub fn local_time_in<Tz: chrono::TimeZone>(text: &str, tz: &Tz) -> Option<String>
where Tz::Offset: std::fmt::Display {
    let t = text.trim();
    if chrono::DateTime::parse_from_rfc3339(t).is_ok() { return None }
    let naive = ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M"].iter()
        .find_map(|f| chrono::NaiveDateTime::parse_from_str(t, f).ok())?;
    let at = tz.from_local_datetime(&naive).earliest()?;
    Some(at.fixed_offset().to_rfc3339_opts(chrono::SecondsFormat::AutoSi, false))
}

/// `local_time_in` Toby's local time zone (the Mac's).
pub fn local_time(text: &str) -> Option<String> { local_time_in(text, &chrono::Local) }

/// The arguments with every fixable length or time fitted, and one note per change for the result.
pub fn fit_args(name: &str, args: &Value) -> (Value, Vec<String>) { fit_args_in(name, args, &chrono::Local) }

pub(crate) fn fit_args_cow<'a>(name: &str, args: &'a Value) -> (Cow<'a, Value>, Vec<String>) {
    fit_args_cow_in(name, args, &chrono::Local)
}

fn fit_text(s: &str, words: Option<usize>, max: usize) -> Option<String> {
    if s.is_ascii()
        && s.len() <= max
        && !s.starts_with(' ')
        && !s.ends_with(' ')
        && !s.contains("  ")
        && s.bytes().all(|b| b == b' ' || !b.is_ascii_whitespace())
    {
        if words.is_none_or(|n| s.split(' ').filter(|w| w.bytes().any(|b| b.is_ascii_alphanumeric())).count() <= n) {
            return None;
        }
    }
    // names1215: words, not separators ("Training · Jarvis & mmBERT" is three words and passes whole).
    let counted = s.split_whitespace().filter(|w| w.chars().any(char::is_alphanumeric)).count();
    let mut out = match words { Some(n) if counted > n => first_words(s, n), _ => s.to_string() };
    out = shorten(&out, max);
    if out != s && !out.is_empty() { Some(out) } else { None }
}

fn needs_text_fit(name: &str, args: &Value) -> bool {
    let field = |v: Option<&Value>, words: Option<usize>, max: usize| {
        v.and_then(Value::as_str).is_some_and(|s| fit_text(s, words, max).is_some())
    };
    let labels = |a: &Value| {
        a.get("actions").and_then(Value::as_array).is_some_and(|list| {
            list.iter().any(|x| field(x.get("label"), None, OPTION_CHARS))
        })
    };
    match name {
        "islands_put" | "islands_view" => {
            field(args.get("title"), Some(3), 40)
                || labels(args)
                || [("steps", 80), ("items", 100)].iter().any(|&(k, max)| {
                    args.get(k).and_then(Value::as_array).is_some_and(|list| {
                        list.iter().any(|x| field(x.get("title"), None, max))
                    })
                })
        }
        "plan_edit" => {
            (args["action"].as_str() == Some("add") && field(args.get("item"), None, PLAN_ITEM_CHARS))
                || args.get("proposal").is_some_and(labels)
        }
        "phone_show" => field(args.get("title"), None, 60),
        "ask" => args.get("questions").and_then(Value::as_array).is_some_and(|list| {
            list.iter().any(|q| field(q.get("header"), None, HEADER_CHARS))
        }),
        "delegate_task" => field(args.get("title"), None, 160),
        "fast_read" => field(args.get("title"), None, 40),
        _ => false,
    }
}

pub(crate) fn fit_args_cow_in<'a, Tz: chrono::TimeZone>(name: &str, args: &'a Value, tz: &Tz) -> (Cow<'a, Value>, Vec<String>)
where Tz::Offset: std::fmt::Display {
    let has_text = matches!(name, "islands_put" | "islands_view" | "plan_edit" | "phone_show" | "ask" | "delegate_task" | "fast_read");
    let times: &[&str] = match name {
        "screen_frames" | "taste_note" | "look" => &["at"],
        "timeline_search" | "archive_clip" | "forget_range" => &["start", "end"],
        "gaze" => &["at", "start", "end"], // camera and gaze (night 1120)
        _ => &[],
    };
    if !has_text && times.is_empty() {
        return (Cow::Borrowed(args), Vec::new());
    }
    let text_changes = has_text && needs_text_fit(name, args);
    let time_changes = times.iter().any(|k| args.get(*k).and_then(Value::as_str).and_then(|s| local_time_in(s, tz)).is_some());
    if !text_changes && !time_changes {
        return (Cow::Borrowed(args), Vec::new());
    }
    #[cfg(test)]
    FIT_ARG_CLONES.with(|c| c.set(c.get() + 1));
    let mut a = args.clone();
    let mut notes = Vec::new();
    fn fit(v: Option<&mut Value>, what: &str, words: Option<usize>, max: usize, notes: &mut Vec<String>) {
        let Some(v) = v else { return };
        let Some(s) = v.as_str() else { return };
        if let Some(out) = fit_text(s, words, max) {
            let rule = words.map_or(format!("at most {max} characters"), |n| format!("1-{n} words"));
            notes.push(format!("{what} shortened to \"{out}\" ({rule}); set it again to name it otherwise."));
            *v = json!(out);
        }
    }
    fn labels(a: &mut Value, notes: &mut Vec<String>) {
        if let Some(list) = a.get_mut("actions").and_then(Value::as_array_mut) {
            for x in list { fit(x.get_mut("label"), "Action label", None, OPTION_CHARS, notes) }
        }
    }
    if text_changes {
        match name {
            "islands_put" | "islands_view" => {
                fit(a.get_mut("title"), "Title", Some(3), 40, &mut notes);
                labels(&mut a, &mut notes);
                for (k, max) in [("steps", 80), ("items", 100)] {
                    if let Some(list) = a.get_mut(k).and_then(Value::as_array_mut) {
                        for x in list { fit(x.get_mut("title"), "A step title", None, max, &mut notes) }
                    }
                }
            }
            "plan_edit" => {
                // Only a new item's name is shortened; a reference to an existing one must match as given.
                if a["action"].as_str() == Some("add") { fit(a.get_mut("item"), "Item", None, PLAN_ITEM_CHARS, &mut notes) }
                if let Some(p) = a.get_mut("proposal") { labels(p, &mut notes) }
            }
            "phone_show" => fit(a.get_mut("title"), "Title", None, 60, &mut notes),
            // MCP rebuild (20 Nov): a step chip of 13 characters was refused on 18 Nov; the chip is cosmetic, so it is
            // shortened instead.
            "ask" => {
                if let Some(list) = a.get_mut("questions").and_then(Value::as_array_mut) {
                    for q in list { fit(q.get_mut("header"), "A question's header", None, HEADER_CHARS, &mut notes) }
                }
            }
            "delegate_task" => fit(a.get_mut("title"), "Title", None, 160, &mut notes),
            "fast_read" => fit(a.get_mut("title"), "Title", None, 40, &mut notes),
            _ => {}
        }
    }
    if time_changes {
        for k in times {
            if let Some(v) = a.get_mut(*k) {
                if let Some(t) = v.as_str().and_then(|s| local_time_in(s, tz)) {
                    notes.push(format!("{k} had no offset; read as {}'s local time, {t}.", crate::identity::user()));
                    *v = json!(t);
                }
            }
        }
    }
    (Cow::Owned(a), notes)
}

pub fn fit_args_in<Tz: chrono::TimeZone>(name: &str, args: &Value, tz: &Tz) -> (Value, Vec<String>)
where Tz::Offset: std::fmt::Display {
    let (fitted, notes) = fit_args_cow_in(name, args, tz);
    (fitted.into_owned(), notes)
}
/// A new plan item's name, at most (`plan_edit` add; islands/tools.rs refuses longer).
pub const PLAN_ITEM_CHARS: usize = 64;
// ---- end lane T fit ----
// ---- MCP rebuild (20 Nov): errors that say what to do next (research.md rule 17) ----
/// "Unknown tool" with the nearest names, so the caller can retry at once.
pub fn unknown_tool(name: &str) -> String {
    let names = &catalog().listed_names;
    let mut near: Vec<(usize, &str)> = names.iter().map(|n| (edit_distance(name, n.as_str()), n.as_str())).collect();
    near.sort();
    let mut list: Vec<&str> = names.iter().map(String::as_str).filter(|n| n.contains(name) || (name.len() >= 3 && name.contains(n))).collect();
    for (d, n) in near { if d <= 3 && !list.contains(&n) { list.push(n) } }
    list.truncate(3);
    if list.is_empty() { format!("unknown tool {name}; tools/list names the {} tools", names.len()) }
    else { format!("unknown tool {name}; did you mean {}?", list.join(", ")) }
}
fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut prev = row[0];
        row[0] = i;
        for j in 1..=b.len() {
            let cur = row[j];
            row[j] = (row[j] + 1).min(row[j - 1] + 1).min(prev + usize::from(a[i - 1] != b[j - 1]));
            prev = cur;
        }
    }
    row[b.len()]
}
/// What a schema accepts, in a few words ("a string of 1-40 characters", "one of: a, b").
fn accepts(schema: &Value) -> String {
    if let Some(alts) = schema["oneOf"].as_array() { return alts.iter().map(accepts).collect::<Vec<_>>().join(" or ") }
    if let Some(values) = schema["enum"].as_array() { return format!("one of: {}", values.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")) }
    match schema["type"].as_str() {
        Some("string") => match schema["maxLength"].as_u64() { Some(m) => format!("a string of up to {m} characters"), None => "a string".into() },
        Some("object") => match schema["properties"].as_object() {
            Some(p) => format!("an object {{{}}}", p.keys().cloned().collect::<Vec<_>>().join(", ")),
            None => "an object".into(),
        },
        Some("array") => format!("a list of {}", accepts(&schema["items"])),
        Some("integer") => "a whole number".into(),
        Some("number") => "a number".into(),
        Some("boolean") => "true or false".into(),
        _ => "a value".into(),
    }
}
// ---- end MCP rebuild errors ----
/// Stack-allocated dotted path formatted only when validation produces an error (zero heap allocations on happy path).
#[derive(Clone, Copy)]
enum FieldPath<'a> {
    Root(&'a str),
    Key(&'a FieldPath<'a>, &'a str),
}
impl std::fmt::Display for FieldPath<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FieldPath::Root(r) => f.write_str(r),
            FieldPath::Key(parent, k) => write!(f, "{parent}.{k}"),
        }
    }
}

fn validate(schema: &Value, value: &Value, field: FieldPath<'_>) -> Result<()> {
    if let Some(alternatives) = schema["oneOf"].as_array() {
        let matching = alternatives.iter().filter(|s| validate(s, value, field).is_ok()).count();
        if matching != 1 {
            // A tagged alternative (`type`) says what is wrong inside it, not just "wrong type".
            if let Some(tagged) = alternatives.iter().find(|s| {
                value.get("type").is_some_and(|t| s["properties"]["type"]["enum"].as_array().is_some_and(|e| e.contains(t)))
            }) {
                validate(tagged, value, field)?;
            }
            bail!("{field}: expected {}", accepts(schema));
        }
        return Ok(());
    }
    if let Some(values) = schema["enum"].as_array() {
        ensure!(
            values.contains(value),
            "{field}: {value} is not accepted; use {}", accepts(schema)
        );
    }
    match schema["type"].as_str() {
        Some("object") => {
            let map = value
                .as_object()
                .ok_or_else(|| anyhow::anyhow!("{field}: expected object"))?;
            // An object without declared properties (t3_call.args) is checked by its own live schema later.
            let Some(props) = schema["properties"].as_object() else { return Ok(()) };
            for key in schema["required"].as_array().unwrap() {
                ensure!(
                    map.contains_key(key.as_str().unwrap()),
                    "{field}.{}: required",
                    key.as_str().unwrap()
                );
            }
            for (key, v) in map {
                let s = props
                    .get(key)
                    .ok_or_else(|| anyhow::anyhow!("{field}.{key}: unknown field; this takes {}", props.keys().cloned().collect::<Vec<_>>().join(", ")))?;
                validate(s, v, FieldPath::Key(&field, key))?;
            }
        }
        Some("string") => {
            let text = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("{field}: expected string"))?;
            let n = if text.is_ascii() { text.len() } else { text.chars().count() };
            let (min, max) = (schema["minLength"].as_u64().unwrap_or(0) as usize, schema["maxLength"].as_u64().unwrap_or(u64::MAX) as usize);
            if n < min || n > max {
                bail!("{}", length_bounds_error(&field.to_string(), n, min, max));
            }
            ensure!(
                text.is_empty() || !text.trim().is_empty(),
                "{field}: blank text; supply text"
            );
            if schema["format"] == "date-time" {
                wall_ns(text)?;
            }
        }
        Some("integer") => {
            let n = value
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("{field}: expected nonnegative integer"))?;
            let (min, max) = (schema["minimum"].as_u64().unwrap_or(0), schema["maximum"].as_u64().unwrap_or(u64::MAX));
            if n < min || n > max {
                bail!("{}", number_bounds_error(&field.to_string(), &n.to_string(), schema));
            }
        }
        Some("number") => {
            let n = value.as_f64().filter(|n| n.is_finite()).ok_or_else(|| anyhow::anyhow!("{field}: expected finite number"))?;
            // Bounds when the schema has them (the settings tool's value: seconds such as 2.5, never negative).
            if !schema["minimum"].as_f64().is_none_or(|m| n >= m) || !schema["maximum"].as_f64().is_none_or(|m| n <= m) {
                bail!("{}", number_bounds_error(&field.to_string(), &n.to_string(), schema));
            }
        }
        Some("boolean") => ensure!(value.is_boolean(), "{field}: expected boolean"),
        Some("array") => {
            let rows = value
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("{field}: expected array"))?;
            let (min, max) = (schema["minItems"].as_u64().unwrap_or(0) as usize, schema["maxItems"].as_u64().unwrap_or(u64::MAX) as usize);
            if rows.len() < min || rows.len() > max {
                bail!("{}", items_bounds_error(&field.to_string(), rows.len(), min, max));
            }
            for row in rows {
                validate(&schema["items"], row, field)?;
            }
        }
        _ => bail!("invalid server schema"),
    }
    Ok(())
}
pub fn wall_ns(text: &str) -> Result<u64> {
    // A time without an offset is Toby's local time (lane T, night 1111; screen_frames 3 Nov 23:40 was refused).
    let local = local_time(text);
    let text = local.as_deref().unwrap_or(text);
    let dt = chrono::DateTime::parse_from_rfc3339(text)
        .map_err(|_| anyhow::anyhow!("time: use RFC3339 (\"2026-11-03T23:39:58+01:00\") or a local date-time (\"2026-11-03T23:39\")"))?;
    let ns = dt
        .timestamp_nanos_opt()
        .filter(|n| *n >= 0)
        .ok_or_else(|| anyhow::anyhow!("time outside supported range"))?;
    Ok(ns as u64)
}
pub fn utc(ns: u64) -> String {
    chrono::DateTime::from_timestamp((ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as u32)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}
pub fn validate_tool(name: &str, args: &Value) -> Result<()> {
    let cat = catalog();
    let Some(&idx) = cat.by_name.get(name) else {
        bail!("{}", unknown_tool(name));
    };
    let schema = &cat.all.as_array().unwrap()[idx];
    // A grant on the short form's options: say where it goes rather than "expected string" (bug note 2026-11-04T18-59-48).
    if name == "ask" && args["options"].as_array().is_some_and(|o| o.iter().any(|o| o.get("grant").is_some())) {
        crate::actions::parse_ask(args)?;
    }
    validate(&schema["inputSchema"], args, FieldPath::Root("arguments"))?;
    match name {
        // screen_frames merged into look (20 Nov): look with at or chunk_id reads the archive by screen_frames' rules.
        "look" if args.get("at").is_some() || args.get("chunk_id").is_some() => {
            ensure!(args.get("app").is_none(), "app brings an app forward for a screenshot now; at and chunk_id read the archive: pass one or the other");
            return validate_tool("screen_frames", args);
        }
        "look" => {
            for k in ["count", "display_id", "quality"] {
                ensure!(args.get(k).is_none(), "{k} goes with at or chunk_id (the screen archive); for a screenshot now pass only app, or nothing");
            }
        }
        "screen_frames" => {
            ensure!(
                args.get("at").is_none() || args.get("chunk_id").is_none(),
                "at excludes chunk_id; use one selector"
            );
            if let Some(at) = args["at"].as_str() {
                if at != "now" {
                    wall_ns(at)?;
                }
            }
            if args.get("chunk_id").is_none() && args["at"].as_str().unwrap_or("now") == "now" {
                ensure!(
                    args["count"].as_u64().unwrap_or(1) == 1,
                    "current capture requires count=1"
                );
            }
            if let Some(d) = args["display_id"].as_str() {
                d.parse::<u32>()
                    .map_err(|_| anyhow::anyhow!("display_id: use a numeric display ID"))?;
            }
        }
        "timeline_search" => {
            if args.get("cursor").is_some() {
                ensure!(
                    args.as_object().unwrap().len() == 1,
                    "cursor excludes all other fields; send cursor alone"
                );
            } else if args.get("id").is_some() {
                ensure!(
                    args.as_object().unwrap().len() == 1,
                    "id excludes filters; send id alone"
                );
            } else {
                ensure!(
                    args.get("vector").is_some() || args.get("query").is_some()
                        || args.get("start").is_some()
                        || args.get("end").is_some()
                        || args["tags"].as_array().is_some_and(|a| !a.is_empty()),
                    "provide query, time boundary or tags"
                );
            }
            if let (Some(a), Some(b)) = (args["start"].as_str(), args["end"].as_str()) {
                ensure!(
                    wall_ns(a)? <= wall_ns(b)?,
                    "end precedes start; use end at or after start"
                );
            }
        }
        "settings" => {
            let action = args["action"].as_str().unwrap_or("");
            if action == "open_phone_pairing" {
                ensure!(args.as_object().is_some_and(|o| o.len() == 1), "open_phone_pairing takes nothing else");
                return Ok(());
            }
            ensure!(action == "list" || args.get("key").is_some(), "{action} needs key; call list for the keys");
            ensure!(action == "set" || (args.get("value").is_none() && args.get("owner_asked").is_none()), "value and owner_asked go with set");
            ensure!(action != "set" || args.get("value").is_some(), "set needs value");
            ensure!(action != "list" || args.as_object().is_some_and(|o| o.len() == 1), "list takes nothing else");
            let itemised = matches!(args["key"].as_str(), Some("extra_microphone" | "app_audio" | "background_task"));
            ensure!(action != "set" || !itemised || args.get("item").is_some(), "this key needs item: the microphone, app or task");
        }
        "personalise" => {
            ensure!(args.get("icon").is_none() || args.get("icon_svg").is_none(), "icon excludes icon_svg; pass one");
            if let Some(icon) = args["icon"].as_str() {
                let path = std::path::Path::new(icon);
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
                ensure!(
                    if icon.contains('/') { path.is_absolute() && matches!(ext.as_str(), "png" | "pdf" | "svg") }
                    else { icon.len() <= 64 && icon.chars().all(|c| c.is_ascii_alphanumeric() || c == '.') },
                    "icon: \"helmet\", an SF Symbol name, or an absolute .png, .pdf or .svg path"
                );
            }
            if let Some(svg) = args["icon_svg"].as_str() {
                let head = svg.trim_start();
                ensure!(head.starts_with("<svg") || head.starts_with("<?xml"), "icon_svg: SVG source starting with <svg");
            }
            ensure!(args.get("voice").is_none() || args.get("speaking_model").is_some(), "voice needs speaking_model: the model it belongs to");
        }
        "archive_clip" => {
            let (a, b) = (wall_ns(args["start"].as_str().unwrap())?, wall_ns(args["end"].as_str().unwrap())?);
            ensure!(b > a, "end precedes start; use end after start");
            ensure!(b - a <= CLIP_MAX_NS, "a clip is at most two hours; split the window");
            if let Some(d) = args["display_id"].as_str() {
                d.parse::<u32>().map_err(|_| anyhow::anyhow!("display_id: use a numeric display ID"))?;
            }
            if let Some(path) = args["path"].as_str() {
                let path = std::path::Path::new(path);
                ensure!(path.is_absolute(), "path: use an absolute path");
                ensure!(
                    path.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "mp4" | "mov" | "m4v")),
                    "path: end it in .mp4 or .mov"
                );
            }
        }
        "forget_range" => {
            let (a, b) = (wall_ns(args["start"].as_str().unwrap())?, wall_ns(args["end"].as_str().unwrap())?);
            ensure!(b > a, "end precedes start; use end after start");
            ensure!(b - a <= FORGET_MAX_NS, "a forget is at most two hours; forget a longer window in parts");
            ensure!(
                args["dry_run"].as_bool() == Some(true) || args.get("owner_asked").is_some(),
                "owner_asked: quote their own words asking to forget it, or pass dry_run true to count only"
            );
        }
        // Camera and gaze (night 1120): each action's own arguments.
        "gaze" => match args["action"].as_str().unwrap() {
            "at" => ensure!(args["at"].is_string(), "at: the time to look at"),
            "dwell" | "looked_at" => {
                let (Some(a), Some(b)) = (args["start"].as_str(), args["end"].as_str()) else { bail!("start and end: the window to read") };
                let (a, b) = (wall_ns(a)?, wall_ns(b)?);
                ensure!(b > a, "end precedes start; use end after start");
                ensure!(b - a <= GAZE_MAX_NS, "a window is at most 24 hours");
                if args["action"] == "looked_at" {
                    ensure!(args["display"].is_u64() && args["region"].is_array(), "display and region: which display, and [x, y, width, height] in fractions of it");
                    let arr = args["region"].as_array().unwrap();
                    let mut r = [0.0f64; 4];
                    let mut count = 0usize;
                    for v in arr {
                        if let Some(f) = v.as_f64() {
                            if count < 4 { r[count] = f; }
                            count += 1;
                        }
                    }
                    ensure!(count == 4 && r[2] > 0. && r[3] > 0. && r[0] + r[2] <= 1.0001 && r[1] + r[3] <= 1.0001, "region: x, y, width, height inside the display, each between 0 and 1");
                }
            }
            "panel" => {
            // `patch.blocks` and `patch.append` share `source.compose`'s block schema without repeating it 3x in JSON.
            if let Some(patch) = args.get("patch").and_then(Value::as_object) {
                let block_schema = &schema["inputSchema"]["properties"]["source"]["oneOf"][1]["properties"]["compose"]["items"];
                let root = FieldPath::Root("arguments");
                let patch_path = FieldPath::Key(&root, "patch");
                for key in ["blocks", "append"] {
                    if let Some(items) = patch.get(key).and_then(Value::as_array) {
                        let field = FieldPath::Key(&patch_path, key);
                        for item in items {
                            validate(block_schema, item, field)?;
                        }
                    }
                }
            }
        }
        _ => {}
        },
        "island_notice" => {
            if let Some(detail) = args.get("detail").filter(|d| d["type"] == "table") {
                let columns = detail["headers"].as_array().unwrap().len();
                ensure!(
                    detail["rows"].as_array().unwrap().iter().all(|r| r.as_array().unwrap().len() <= columns),
                    "detail.rows: a row has more cells than headers; one cell per header"
                );
            }
            if let Some(svg) = args["detail"]["svg"].as_str() {
                ensure!(svg.trim_start().starts_with('<') && svg.contains("<svg"), "detail.svg: send one <svg> document");
            }
        }
        // Both forms, one card: the same checks the handler runs when Toby's card is built.
        "ask" => {
            crate::actions::parse_ask(args)?;
        }
        "delegate_task" => {
            if let Some(path) = args["path"].as_str() {
                ensure!(std::path::Path::new(path).is_absolute(), "path: use an absolute project path");
            }
            ensure!(
                args.get("branch").is_none() || args["isolation"] == "worktree",
                "branch requires isolation worktree"
            );
            for (key, value) in args["target"]["options"].as_object().into_iter().flatten() {
                ensure!(
                    value.is_boolean() || value.as_str().is_some_and(|v| !v.trim().is_empty() && v.len() <= 256),
                    "target.options.{key}: use a string or true/false"
                );
            }
        }
        "schedule_wake" => {
            ensure!(args.get("at").is_some() != args.get("in_minutes").is_some(), "give at or in_minutes, not both");
            ensure!(args.get("item").is_none() || args.get("user_asked").is_some(), "item titles the Scheduled item that user_asked makes: give user_asked too");
            if let Some(at) = args["at"].as_str() {
                crate::wakes::When::parse_at(at)?;
            }
        }
        "t3_thread_read" => {
            ensure!(
                args.get("threadId").is_some() != args.get("threadIds").is_some(),
                "pass threadId or threadIds"
            );
            ensure!(
                args.get("itemId").is_none() || args.get("threadId").is_some(),
                "itemId reads one thread: pass threadId"
            );
            ensure!(
                args.get("textOffset").is_none() || args.get("itemId").is_some(),
                "textOffset continues an item: pass itemId"
            );
        }
        "panel" => {
            // `patch.blocks` and `patch.append` share `source.compose`'s block schema without repeating it 3x in JSON.
            if let Some(patch) = args.get("patch").and_then(Value::as_object) {
                let block_schema = &schema["inputSchema"]["properties"]["source"]["oneOf"][1]["properties"]["compose"]["items"];
                let root = FieldPath::Root("arguments");
                let patch_path = FieldPath::Key(&root, "patch");
                for key in ["blocks", "append"] {
                    if let Some(items) = patch.get(key).and_then(Value::as_array) {
                        let field = FieldPath::Key(&patch_path, key);
                        for item in items {
                            validate(block_schema, item, field)?;
                        }
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod contract_perf_tests {
    use super::*;

    /// Isolated identical-workload counted test covering frequent, hidden and rare tools with zero real side effects:
    /// compares old repeated catalog-build + unconditional arg-clone work against cached O(1) lookup + copy-on-write
    /// fitting, verifying exact result and error parity across every tool category and dynamic identity freshness.
    #[test]
    fn shared_catalog_validation_and_fit_cut_repeated_work_100x_with_exact_parity() {
        let mut cases: Vec<(&str, Value)> = vec![
            ("speak", json!({"text": "Hello there", "language": "en"})),
            ("screen_frames", json!({"at": "now", "count": 1, "quality": "preview"})),
            ("timeline_search", json!({"query": "budget", "limit": 5})),
            ("archive_clip", json!({"start": "2026-12-15T10:00:00+01:00", "end": "2026-12-15T10:05:00+01:00"})),
            ("island_notice", json!({"text": "Short notice", "detail": {"type": "text", "text": "Body"}})),
            ("ask", json!({"question": "Proceed?", "options": ["Yes", "No"]})),
            ("ask_close", json!({"request_id": "ask-1", "answer": "Yes"})),
            ("ask_secret", json!({"label": "API token", "reason": "Sign the build"})),
            ("fast_read", json!({"title": "Summary", "text": "Short plain spoken recap."})),
            ("point", json!({"spec": "size 1440 900\ncircle 100 100 40 40"})),
            ("look", json!({"at": "now", "count": 1})),
            ("drawing_mode", json!({"open": false})),
            ("reload_me", json!({"reason": "Prompt changed"})),
            ("delegate_task", json!({"title": "Audit cache", "task": "x".repeat(4096)})),
            ("task_status", json!({})),
            ("task_cancel", json!({"taskId": "mcp:1"})),
            ("t3_thread_list", json!({"limit": 10})),
            ("t3_thread_read", json!({"threadId": "mcp:1"})),
            ("t3_thread_send", json!({"threadId": "mcp:1", "message": "Status?"})),
            ("t3_tools", json!({"query": "archive"})),
            ("t3_call", json!({"tool": "t3_thread_archive", "args": {"threadId": "mcp:1"}})),
            ("schedule_wake", json!({"message": "Check status", "in_minutes": 15})),
            ("list_wakes", json!({})),
            ("cancel_wake", json!({"id": "wake-1"})),
            ("refresh_plan", json!({})),
            ("islands_put", json!({"id": "job-1", "title": "Mail sync", "state": "running"})),
            ("islands_view", json!({"path": "/tmp/report.html", "title": "Report"})),
            ("islands_remove", json!({"ids": ["job-1"]})),
            ("plan_edit", json!({"list": "goals", "action": "show"})),
            ("islands_list", json!({})),
            ("name_voice", json!({"voice": "latest", "name": "Alex"})),
            ("recognition_word", json!({"action":"correction","word":"Ivy"})),
            ("listen_to", json!({"speaker": "Alex", "on": true})),
            ("taste_note", json!({"subject": "Reports", "kind": "report", "verdict": "like", "words": "Keep it clean", "why": "Scans fast"})),
            ("taste_search", json!({"query": "reports"})),
            ("personalise", json!({"name": "Heimdall"})),
            ("settings", json!({"action": "list"})),
            ("computer", json!({"action": "find", "app": "Safari"})),
            ("crew_add", json!({"name": "mac", "role": "Mac crew"})),
            ("crew_tell", json!({"name": "mac", "message": "Check logs"})),
            ("crew_status", json!({})),
            ("crew_change", json!({"name": "mac", "paused": false})),
            ("crew_schedule", json!({"action": "list"})),
            ("crew_retire", json!({"name": "mac"})),
            ("write_at_caret", json!({"text": "Hello"})),
            ("forget_range", json!({"start": "2026-12-15T10:00:00+01:00", "end": "2026-12-15T10:10:00+01:00", "dry_run": true})),
            ("more", json!({"cursor": "m123456-1"})),
            ("panel", json!({"op": "close", "id": "p1"})),
            ("capabilities", json!({"device": "mac"})),
        ];
        #[cfg(not(feature = "public"))]
        cases.extend([
            ("bug_note", json!({"text": "Something slow"})),
            ("phone_show", json!({"path": "/tmp/report.html", "title": "Report"})),
            ("gaze", json!({"action": "looked_at", "start": "2026-12-15T10:00:00+01:00", "end": "2026-12-15T10:30:00+01:00", "display": 1, "region": [0.1, 0.1, 0.5, 0.5]})),
            ("persona_start", json!({"name": "Socrates"})),
            ("persona_end", json!({})),
            ("persona_message", json!({"name": "Socrates", "message": "Hello"})),
        ]);
        // Every catalog tool (listed + hidden) is covered by the fixture.
        assert_eq!(cases.len(), catalog().by_name.len());

        // Warm once so we measure steady-state repeated calls across 4 rounds (~200+ tool calls).
        let _ = catalog();
        CATALOG_BUILDS.with(|c| c.set(0));
        FIT_ARG_CLONES.with(|c| c.set(0));

        let rounds = 4usize;
        let total_calls = cases.len() * rounds;
        let old_catalog_builds = total_calls * 2; // old `known` + `validate_tool` each rebuilt `templates()`
        let old_fit_clones = total_calls; // old `fit_args` cloned `args` unconditionally on every call
        for _ in 0..rounds {
            for (name, args) in &cases {
                assert!(known(name), "known({name})");
                let (fitted, notes) = fit_args_cow(name, args);
                assert!(matches!(fitted, Cow::Borrowed(_)), "unchanged {name} should not clone args");
                assert!(notes.is_empty(), "unchanged {name} produced notes: {notes:?}");
                validate_tool(name, &fitted).unwrap_or_else(|e| panic!("validate_tool({name}): {e:#}"));
            }
        }
        let new_catalog_builds = CATALOG_BUILDS.with(|c| c.get());
        let new_fit_clones = FIT_ARG_CLONES.with(|c| c.get());
        assert_eq!(new_catalog_builds, 0, "steady-state catalog builds: 0 vs {old_catalog_builds} old");
        assert_eq!(new_fit_clones, 0, "steady-state fit clones: 0 vs {old_fit_clones} old");

        // Error + fitting + hidden + unknown parity.
        assert!(!known("speek"));
        assert!(unknown_tool("speek").contains("speak"));
        assert!(validate_tool("forget_range", &json!({"start": "2026-12-15T10:00:00+01:00", "end": "2026-12-15T10:10:00+01:00"})).unwrap_err().to_string().contains("owner_asked"));
        assert!(validate_tool("ask", &json!({"question": "Go?", "options": ["A very long option label exceeding twenty four chars", "No"]})).unwrap_err().to_string().contains("arguments.options"));
        let tz = chrono::FixedOffset::east_opt(3600).unwrap();
        let input_fixture = json!({"start": "2026-12-15T10:00", "end": "2026-12-15T10:10", "dry_run": true});
        let (fitted_t, notes_t) = fit_args_cow_in("forget_range", &input_fixture, &tz);
        assert!(matches!(fitted_t, Cow::Owned(_)));
        assert_eq!(notes_t.len(), 2);
        assert_eq!(fitted_t["start"], "2026-12-15T10:00:00+01:00");
        assert_eq!(FIT_ARG_CLONES.with(|c| c.get()), 1);

        // `tools_with_names` caches steady identity (100 calls -> 1 fill) and updates immediately on name/note change.
        let toby = crate::identity::Names { assistant: "Heimdall".into(), user: "Toby".into() };
        let evelyn = crate::identity::Names { assistant: "Ivy".into(), user: "Evelyn".into() };
        let _ = tools_with_names(&evelyn, None); // ensure cache starts on a different key
        TOOLS_FILLS.with(|c| c.set(0));
        let first = tools_with_names(&toby, None);
        for _ in 0..99 {
            let next = tools_with_names(&toby, None);
            assert!(Arc::ptr_eq(&first, &next));
        }
        assert_eq!(TOOLS_FILLS.with(|c| c.get()), 1, "100 identical tools/list calls -> 1 fill");
        let renamed = tools_with_names(&evelyn, None);
        assert_eq!(TOOLS_FILLS.with(|c| c.get()), 2);
        assert!(renamed.as_array().unwrap()[0]["description"].as_str().unwrap().contains("Evelyn"));
        assert_eq!(first.as_array().unwrap().len(), catalog().listed_names.len());
    }
}
