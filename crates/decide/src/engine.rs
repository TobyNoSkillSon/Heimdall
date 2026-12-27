//! Runtime-selected external decider integration and first-party V8/V9 built-in profile adapters
//! for `heimdall-engines` (contract v1).
//!
//! External deciders receive architecture-independent structured JSON inputs (`schema: 1`, `task`,
//! `input`) rather than d1-2B/mmBERT prompt templates or tensor layouts. Every chunk and final
//! decision is strictly validated before returning to the pipeline; invalid output calls
//! `heimdall_engines::invalidate` with a generic reason and falls back to the native legacy engine
//! unless the request was cancelled/preempted.
use crate::{
    names::{self, Names},
    precision::{DeciderModel, Pick, Precision},
    send::{self, Choice, Fitted, Prediction, Snapshot},
    send_v3, suggest, tabs, Answer, CommandIntent, CommandSelection, DecisionInput, Role,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
    time::Duration,
};

/// Stable task payload schema version for external decider packages.
pub const SCHEMA_VERSION: u64 = 1;

/// First-party built-in provider IDs registered under `Capability::Decider`.
pub const BUILTIN_V8: &str = "v8";
pub const BUILTIN_V9: &str = "v9";
pub const BUILTIN_IDS: [&str; 2] = [BUILTIN_V8, BUILTIN_V9];

/// Stable external decider task names.
pub const TASK_SEND: &str = "send";
pub const TASK_COMMAND_CHECK: &str = "command_check";
pub const TASK_SUGGEST: &str = "suggest";
pub const TASK_TAB_SWITCH: &str = "tab_switch";

/// Generic invalidation reasons reported to `heimdall-engines` (never raw errors, paths or prompts).
pub const REASON_INVALID_OUTPUT: &str = "invalid_decider_output";
pub const REASON_INVALID_STREAM: &str = "invalid_decider_stream";

/// Bounds enforced on external decider inputs, streamed chunks and token counts.
pub const MAX_EXTERNAL_INPUT_BYTES: usize = 16_384;
pub const MAX_STREAM_CHUNKS: usize = 64;
pub const MAX_CHUNK_BYTES: usize = 4_096;
pub const MAX_STAGE_BYTES: usize = 64;
pub const MAX_EXTERNAL_TOKENS: u64 = 1_000_000;

/// Registers the first-party built-in decider providers (`v8`, `v9`) with `heimdall-engines`.
pub fn register_builtins() {
    for id in BUILTIN_IDS {
        heimdall_engines::register_builtin(heimdall_engines::Capability::Decider, id);
    }
}

/// Resolved first-party built-in decider profile (`v8` or `v9`). Assets stay in place under
/// `models/decide`; defaults remain local and never cross the settings wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinProfile {
    pub id: &'static str,
    pub pick: Pick,
    /// Optional warm-up override from local manifest defaults (`None` uses the model's default).
    pub warm_up: Option<bool>,
}

/// Validates and resolves a built-in provider ID and its merged local defaults into a native `Pick`.
pub fn resolve_builtin(
    id: &str,
    defaults: &Value,
    fallback_precision: Precision,
) -> Result<BuiltinProfile> {
    let map = match defaults {
        Value::Null => None,
        Value::Object(m) => Some(m),
        _ => bail!("builtin decider defaults must be a JSON object"),
    };
    let precision = match map.and_then(|m| m.get("precision")) {
        None | Some(Value::Null) => None,
        Some(v) => {
            let key = v
                .as_str()
                .context("builtin decider default 'precision' must be a string")?;
            Some(Precision::from_key(key).context("unknown builtin decider precision")?)
        }
    };
    let warm_up = match map.and_then(|m| m.get("warm_up")) {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_bool()
                .context("builtin decider default 'warm_up' must be a boolean")?,
        ),
    };
    match id {
        BUILTIN_V8 => Ok(BuiltinProfile {
            id: BUILTIN_V8,
            pick: Pick::new(DeciderModel::V8, precision.unwrap_or(Precision::Int4)),
            warm_up,
        }),
        BUILTIN_V9 => Ok(BuiltinProfile {
            id: BUILTIN_V9,
            pick: Pick::new(DeciderModel::V9, precision.unwrap_or(fallback_precision)),
            warm_up,
        }),
        _ => bail!("unknown builtin decider provider"),
    }
}

/// Transport boundary over `heimdall-engines` for `Capability::Decider`.
/// Production uses [`host_transport`]; tests may inject deterministic in-memory or subprocess transports.
pub trait ExternalTransport: Send + Sync {
    fn is_active(&self) -> bool;
    fn current_id(&self) -> String;
    fn request(
        &self,
        data: Value,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
        chunk: &mut dyn FnMut(Value) -> Result<()>,
    ) -> Result<Value>;
    fn invalidate(&self, reason: &str);
}

struct HostTransport;

impl ExternalTransport for HostTransport {
    fn is_active(&self) -> bool {
        heimdall_engines::active(heimdall_engines::Capability::Decider)
    }
    fn current_id(&self) -> String {
        heimdall_engines::current(heimdall_engines::Capability::Decider)
    }
    fn request(
        &self,
        data: Value,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
        chunk: &mut dyn FnMut(Value) -> Result<()>,
    ) -> Result<Value> {
        heimdall_engines::request(
            heimdall_engines::Capability::Decider,
            data,
            timeout,
            cancelled,
            chunk,
        )
    }
    fn invalidate(&self, reason: &str) {
        heimdall_engines::invalidate(heimdall_engines::Capability::Decider, reason);
    }
}

/// Returns the production transport backed by `heimdall-engines`.
pub fn host_transport() -> Arc<dyn ExternalTransport> {
    Arc::new(HostTransport)
}

/// Per-request deadline passed to `heimdall-engines`, sized slightly below the send worker's
/// watchdog so timeouts surface cleanly through the engine transport and fallback path.
pub fn timeout_for(token_bound: usize) -> Duration {
    let ms = (800 + token_bound.min(send::WINDOW) as u64).clamp(1_200, 2_800);
    Duration::from_millis(ms)
}

/// The allowlisted ack option keys (without `en_` prefix) derived from the v5 dispatch question.
pub fn known_ack_keys() -> &'static BTreeSet<String> {
    static KEYS: OnceLock<BTreeSet<String>> = OnceLock::new();
    KEYS.get_or_init(|| {
        send_v3::question_v5()["criteria"]
            .as_object()
            .expect("bundled dispatch-v5.json has criteria object")
            .keys()
            .filter(|k| !send_v3::PLAIN.contains(&k.as_str()))
            .cloned()
            .collect()
    })
}

#[derive(Clone, Debug)]
struct BoundedConversation {
    turns: Vec<Value>,
    pending: Vec<Value>,
    current: Value,
    dropped_turns: usize,
    pending_truncated: bool,
    total_bytes: usize,
}

fn turn_bytes(speaker: &str, text: &str) -> usize {
    speaker.len() + text.len() + 4
}

fn pack_snapshot(snapshot: &Snapshot, names: &Names, budget_bytes: usize) -> BoundedConversation {
    // Pending speech is preserved newest-first; only its oldest prefix is trimmed if over budget.
    let mut pending_rev: Vec<(String, String)> = Vec::new();
    let mut used = 0usize;
    let mut pending_truncated = false;
    for t in snapshot.pending.iter().rev() {
        let speaker = names.label(&t.speaker).into_owned();
        let cost = turn_bytes(&speaker, &t.text);
        if used + cost <= budget_bytes {
            used += cost;
            pending_rev.push((speaker, t.text.clone()));
        } else {
            pending_truncated = true;
            if pending_rev.is_empty() {
                let text_budget = budget_bytes.saturating_sub(speaker.len() + 4);
                let tail = crate::newest_suffix(&t.text, text_budget).to_owned();
                used += turn_bytes(&speaker, &tail);
                pending_rev.push((speaker, tail));
            }
            break;
        }
    }
    pending_rev.reverse();

    // Prior conversation turns fill whatever byte budget remains, newest-first. The
    // conversation also lists unsent speech among its turns; that speech is already in
    // `pending`/`current`, so it is not sent twice and never crowds out real history.
    let pending_seqs: BTreeSet<u64> = snapshot.pending.iter().map(|t| t.seq).collect();
    let mut turns_rev: Vec<(String, String)> = Vec::new();
    // Oldest `dropped_turns` snapshot turns did not fit (the `trim_history` contract).
    let mut dropped_turns = 0usize;
    for (idx, t) in snapshot.turns.iter().enumerate().rev() {
        if pending_seqs.contains(&t.seq) {
            continue;
        }
        let speaker = names.label(&t.speaker).into_owned();
        let cost = turn_bytes(&speaker, &t.text);
        if used + cost <= budget_bytes {
            used += cost;
            turns_rev.push((speaker, t.text.clone()));
        } else {
            dropped_turns = idx + 1;
            break;
        }
    }
    turns_rev.reverse();

    let current = pending_rev
        .last()
        .map(|(s, t)| json!({"speaker": s, "text": t}))
        .unwrap_or_else(|| json!({"speaker": "", "text": ""}));
    let pending = pending_rev
        .into_iter()
        .map(|(s, t)| json!({"speaker": s, "text": t}))
        .collect();
    let turns = turns_rev
        .into_iter()
        .map(|(s, t)| json!({"speaker": s, "text": t}))
        .collect();

    BoundedConversation {
        turns,
        pending,
        current,
        dropped_turns,
        pending_truncated,
        total_bytes: used,
    }
}

/// Builds the bounded, architecture-independent external request for task `"send"`.
pub fn fit_send_request(snapshot: &Snapshot, names: &Names) -> Fitted {
    let packed = pack_snapshot(snapshot, names, MAX_EXTERNAL_INPUT_BYTES);
    let ack_options: Vec<&str> = known_ack_keys().iter().map(String::as_str).collect();
    let request = json!({
        "schema": SCHEMA_VERSION,
        "task": TASK_SEND,
        "input": {
            "assistant_name": names.assistant,
            "user_name": names.user,
            "agent_state": if snapshot.working { "working" } else { "idle" },
            "turns": packed.turns,
            "pending": packed.pending,
            "current": packed.current,
            "ack_options": ack_options,
        }
    });
    Fitted {
        request,
        context_tokens: packed.total_bytes / 4,
        dropped_turns: packed.dropped_turns,
        pending_truncated: packed.pending_truncated,
    }
}

/// Builds the bounded, architecture-independent external request for task `"suggest"`.
pub fn fit_suggest_request(snapshot: &Snapshot, names: &Names) -> Fitted {
    let packed = pack_snapshot(snapshot, names, MAX_EXTERNAL_INPUT_BYTES);
    let request = json!({
        "schema": SCHEMA_VERSION,
        "task": TASK_SUGGEST,
        "input": {
            "assistant_name": names.assistant,
            "user_name": names.user,
            "agent_state": if snapshot.working { "working" } else { "idle" },
            "turns": packed.turns,
            "pending": packed.pending,
            "current": packed.current,
            "options": ["no", "yes"],
        }
    });
    Fitted {
        request,
        context_tokens: packed.total_bytes / 4,
        dropped_turns: packed.dropped_turns,
        pending_truncated: packed.pending_truncated,
    }
}

/// Builds the bounded, architecture-independent external request for task `"tab_switch"`.
pub fn fit_tab_request(snapshot: &Snapshot, list: &tabs::TabList, names: &Names) -> Result<Fitted> {
    let offered = list.offered();
    ensure!(!offered.is_empty(), "no open tabs to offer");
    let packed = pack_snapshot(snapshot, names, MAX_EXTERNAL_INPUT_BYTES);
    let tab_items: Vec<Value> = offered
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let title = tabs::clean_title(&t.title);
            let title = if title.is_empty() {
                "Untitled".to_owned()
            } else {
                title
            };
            json!({
                "key": format!("tab_{}", i + 1),
                "title": title,
                "site": tabs::site(&t.url),
            })
        })
        .collect();
    let request = json!({
        "schema": SCHEMA_VERSION,
        "task": TASK_TAB_SWITCH,
        "input": {
            "assistant_name": names.assistant,
            "user_name": names.user,
            "agent_state": if snapshot.working { "working" } else { "idle" },
            "turns": packed.turns,
            "pending": packed.pending,
            "current": packed.current,
            "active_tab": list.active,
            "tabs": tab_items,
        }
    });
    Ok(Fitted {
        request,
        context_tokens: packed.total_bytes / 4,
        dropped_turns: packed.dropped_turns,
        pending_truncated: packed.pending_truncated,
    })
}

fn role_label(role: &Role, names: &Names) -> String {
    match role {
        Role::Toby => names.label(names::USER_LABEL).into_owned(),
        Role::Agent => names.label(names::ASSISTANT_LABEL).into_owned(),
        Role::Other(speaker) => names.label(speaker).into_owned(),
    }
}

/// Builds the bounded, architecture-independent external request for task `"command_check"`.
pub fn fit_command_request(
    input: &DecisionInput,
    command: CommandSelection,
    names: &Names,
) -> Result<Value> {
    input.validate()?;
    ensure!(command.listed(), "a command check names a listed command");
    let current_speaker = role_label(&input.current.role, names);
    let current_text = input.current.transcript.clone();
    let mut used = turn_bytes(&current_speaker, &current_text);
    ensure!(
        used <= MAX_EXTERNAL_INPUT_BYTES,
        crate::Refused("Current utterance exceeds external decider input budget")
    );

    let raw_pending: Vec<(String, String)> = input
        .pending_transcript
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| match l.split_once(": ") {
            Some((speaker, text)) => (names.label(speaker).into_owned(), text.to_owned()),
            None => (current_speaker.clone(), l.to_owned()),
        })
        .collect();
    let mut pending_rev: Vec<(String, String)> = Vec::new();
    for (speaker, text) in raw_pending.into_iter().rev() {
        let cost = turn_bytes(&speaker, &text);
        if used + cost <= MAX_EXTERNAL_INPUT_BYTES {
            used += cost;
            pending_rev.push((speaker, text));
        } else {
            break;
        }
    }
    pending_rev.reverse();

    let mut turns_rev: Vec<(String, String)> = Vec::new();
    for t in input.context.iter().rev() {
        if t.id == input.current.id {
            continue;
        }
        let speaker = role_label(&t.role, names);
        let cost = turn_bytes(&speaker, &t.transcript);
        if used + cost <= MAX_EXTERNAL_INPUT_BYTES {
            used += cost;
            turns_rev.push((speaker, t.transcript.clone()));
        } else {
            break;
        }
    }
    turns_rev.reverse();

    let pending: Vec<Value> = pending_rev
        .into_iter()
        .map(|(s, t)| json!({"speaker": s, "text": t}))
        .collect();
    let turns: Vec<Value> = turns_rev
        .into_iter()
        .map(|(s, t)| json!({"speaker": s, "text": t}))
        .collect();

    Ok(json!({
        "schema": SCHEMA_VERSION,
        "task": TASK_COMMAND_CHECK,
        "input": {
            "assistant_name": names.assistant,
            "user_name": names.user,
            "command": command.key(),
            "question": command.check_question(),
            "utterance_id": input.current.id,
            "is_final": input.is_final,
            "current": {"speaker": current_speaker, "text": current_text},
            "turns": turns,
            "pending": pending,
            "options": CommandIntent::ALL.map(CommandIntent::key),
        }
    }))
}

/// Validates one streamed `chunk` payload emitted before a decider `result`.
pub fn validate_chunk(
    task: &str,
    allowed_choices: &[&str],
    chunk: &Value,
    seen_chunks: usize,
) -> Result<()> {
    ensure!(
        seen_chunks < MAX_STREAM_CHUNKS,
        "external decider exceeded stream chunk limit"
    );
    let obj = chunk
        .as_object()
        .context("external decider chunk must be a JSON object")?;
    let bytes = serde_json::to_vec(chunk)
        .map(|v| v.len())
        .unwrap_or(usize::MAX);
    ensure!(
        bytes <= MAX_CHUNK_BYTES,
        "external decider chunk exceeded byte limit"
    );
    if let Some(t) = obj.get("task") {
        ensure!(
            t.as_str() == Some(task),
            "external decider chunk task mismatch"
        );
    }
    if let Some(stage) = obj.get("stage") {
        let s = stage
            .as_str()
            .context("external decider chunk stage must be a string")?;
        ensure!(
            s.len() <= MAX_STAGE_BYTES,
            "external decider chunk stage exceeds length bound"
        );
    }
    if let Some(progress) = obj.get("progress") {
        let p = progress
            .as_f64()
            .context("external decider chunk progress must be a number")?;
        ensure!(
            p.is_finite() && (0.0..=1.0).contains(&p),
            "external decider chunk progress must be finite in [0, 1]"
        );
    }
    if let Some(partial) = obj.get("partial_choice") {
        let choice = partial
            .as_str()
            .context("external decider chunk partial_choice must be a string")?;
        ensure!(
            allowed_choices.contains(&choice),
            "external decider chunk partial_choice is not valid for task"
        );
    }
    if let Some(probs) = obj.get("probabilities") {
        let map = probs
            .as_object()
            .context("external decider chunk probabilities must be an object")?;
        for (k, v) in map {
            ensure!(
                allowed_choices.contains(&k.as_str()),
                "external decider chunk probability key is not valid for task"
            );
            let p = v
                .as_f64()
                .context("external decider chunk probability must be a number")?;
            ensure!(
                p.is_finite() && (0.0..=1.0).contains(&p),
                "external decider chunk probability must be finite in [0, 1]"
            );
        }
    }
    Ok(())
}

fn validate_distribution(value: &Value, expected: &[&str]) -> Result<BTreeMap<String, f32>> {
    let obj = value
        .as_object()
        .context("missing option probability object")?;
    ensure!(
        obj.len() == expected.len(),
        "option probability set does not match task schema"
    );
    let mut out = BTreeMap::new();
    let mut sum = 0.0f64;
    for key in expected {
        let p = obj
            .get(*key)
            .and_then(Value::as_f64)
            .context("missing or non-numeric option probability")?;
        ensure!(
            p.is_finite() && (0.0..=1.0).contains(&p),
            "invalid option probability"
        );
        sum += p;
        out.insert((*key).to_owned(), p as f32);
    }
    ensure!(
        (sum - 1.0).abs() <= 0.001,
        "option probabilities must sum to 1"
    );
    Ok(out)
}

fn parse_input_tokens(obj: &serde_json::Map<String, Value>) -> Result<u64> {
    match obj.get("input_tokens") {
        None | Some(Value::Null) => Ok(0),
        Some(v) => {
            let n = v
                .as_u64()
                .context("input_tokens must be a non-negative integer")?;
            ensure!(n <= MAX_EXTERNAL_TOKENS, "input_tokens exceeds bound");
            Ok(n)
        }
    }
}

fn check_task_echo(obj: &serde_json::Map<String, Value>, expected: &str) -> Result<()> {
    if let Some(t) = obj.get("task") {
        ensure!(t.as_str() == Some(expected), "decider result task mismatch");
    }
    Ok(())
}

/// Validates and parses an external decider result for task `"send"`.
pub fn parse_send_result(value: Value, engine_id: &str, chunks: usize) -> Result<Prediction> {
    let obj = value
        .as_object()
        .context("send result must be a JSON object")?;
    check_task_echo(obj, TASK_SEND)?;
    let chosen = obj
        .get("choice")
        .and_then(Value::as_str)
        .context("missing send choice")?;
    let choice = match chosen {
        "send" => Choice::Send,
        "wait" => Choice::Wait,
        "not_for_heimdall" => Choice::NotForHeimdall,
        _ => bail!("unknown send choice"),
    };
    let probabilities = validate_distribution(
        obj.get("probabilities")
            .context("missing send probabilities")?,
        &send_v3::PLAIN,
    )?;
    crate::d1::ensure_max(chosen, &probabilities)?;
    let ack = match obj.get("ack") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let raw = v.as_str().context("ack must be a string or null")?;
            ensure!(
                choice == Choice::Send,
                "ack is only permitted when choice is send"
            );
            let key = raw.strip_prefix("en_").unwrap_or(raw);
            ensure!(known_ack_keys().contains(key), "unknown ack option");
            Some(format!("en_{key}"))
        }
    };
    let input_tokens = parse_input_tokens(obj)?;
    let output = json!({
        "backend": "external",
        "engine": engine_id,
        "task": TASK_SEND,
        "chunks": chunks,
        "result": value,
    });
    Ok(Prediction {
        choice,
        probabilities,
        input_tokens,
        output,
        ack,
    })
}

/// Validates and parses an external decider result for task `"command_check"`.
pub fn parse_command_result(value: Value) -> Result<(Vec<Answer>, u64)> {
    let obj = value
        .as_object()
        .context("command_check result must be a JSON object")?;
    check_task_echo(obj, TASK_COMMAND_CHECK)?;
    let pick = obj
        .get("intent")
        .and_then(Value::as_str)
        .context("missing command intent")?;
    let intent = CommandIntent::ALL
        .into_iter()
        .find(|c| c.key() == pick)
        .context("unknown command intent")?;
    let keys = CommandIntent::ALL.map(CommandIntent::key);
    let probabilities = validate_distribution(
        obj.get("probabilities")
            .context("missing command probabilities")?,
        &keys,
    )?;
    crate::d1::ensure_max(pick, &probabilities)?;
    let input_tokens = parse_input_tokens(obj)?;
    Ok((
        vec![Answer::CommandIntent {
            intent,
            probabilities,
        }],
        input_tokens,
    ))
}

/// Validates and parses an external decider result for task `"suggest"`.
pub fn parse_suggest_result(
    value: Value,
    engine_id: &str,
    chunks: usize,
) -> Result<suggest::Suggestion> {
    let obj = value
        .as_object()
        .context("suggest result must be a JSON object")?;
    check_task_echo(obj, TASK_SUGGEST)?;
    let chosen = obj
        .get("choice")
        .and_then(Value::as_str)
        .context("missing suggest choice")?;
    ensure!(matches!(chosen, "no" | "yes"), "unknown suggest choice");
    let probabilities = validate_distribution(
        obj.get("probabilities")
            .context("missing suggest probabilities")?,
        &["no", "yes"],
    )?;
    crate::d1::ensure_max(chosen, &probabilities)?;
    let input_tokens = parse_input_tokens(obj)?;
    let output = json!({
        "backend": "external",
        "engine": engine_id,
        "task": TASK_SUGGEST,
        "chunks": chunks,
        "result": value,
    });
    Ok(suggest::Suggestion {
        yes: probabilities["yes"],
        choice: chosen == "yes",
        input_tokens,
        output,
    })
}

/// Validates and parses an external decider result for task `"tab_switch"`.
pub fn parse_tab_result(value: Value, offered: usize) -> Result<tabs::TabAnswer> {
    ensure!(
        (1..=tabs::MAX_TABS).contains(&offered),
        "invalid offered tab count"
    );
    let obj = value
        .as_object()
        .context("tab_switch result must be a JSON object")?;
    check_task_echo(obj, TASK_TAB_SWITCH)?;
    let keys: Vec<String> = std::iter::once("none".to_owned())
        .chain((1..=offered).map(|i| format!("tab_{i}")))
        .collect();
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let probabilities = validate_distribution(
        obj.get("probabilities")
            .context("missing tab_switch probabilities")?,
        &key_refs,
    )?;
    let chosen = obj
        .get("choice")
        .and_then(Value::as_str)
        .context("missing tab_switch choice")?;
    crate::d1::ensure_max(chosen, &probabilities)?;
    let tab = match chosen {
        "none" => None,
        t => Some(
            t.strip_prefix("tab_")
                .and_then(|n| n.parse::<usize>().ok())
                .filter(|n| (1..=offered).contains(n))
                .context("unknown tab choice")?,
        ),
    };
    let input_tokens = parse_input_tokens(obj)?;
    Ok(tabs::TabAnswer {
        tab,
        probability: probabilities[chosen],
        probabilities,
        input_tokens,
    })
}

/// Outcome of attempting one request against the active external decider.
pub(crate) enum ExternalOutcome<T> {
    /// External engine returned a strictly validated result.
    Answered {
        value: T,
        raw: Value,
        chunks: usize,
        engine_id: String,
    },
    /// Cancelled/preempted before, during or after the call: never invalidate and never fall back.
    Cancelled,
    /// Transport failure or invalidated output: caller should fall back to legacy if available.
    Fallback(anyhow::Error),
}

/// Executes one external decider request with chunk validation, cancellation handling and
/// invalidation on schema/stream violations.
pub(crate) fn execute_external<T>(
    transport: &dyn ExternalTransport,
    task: &str,
    request_data: Value,
    allowed_choices: &[&str],
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
    parse: impl FnOnce(Value, &str, usize) -> Result<T>,
) -> ExternalOutcome<T> {
    if cancelled() {
        return ExternalOutcome::Cancelled;
    }
    let engine_id = transport.current_id();
    let mut chunks = 0usize;
    let mut invalid_stream = false;
    let mut on_chunk = |chunk: Value| -> Result<()> {
        if cancelled() {
            return Err(anyhow!("cancelled"));
        }
        if let Err(e) = validate_chunk(task, allowed_choices, &chunk, chunks) {
            invalid_stream = true;
            return Err(e);
        }
        chunks += 1;
        Ok(())
    };
    let raw = match transport.request(request_data, timeout, cancelled, &mut on_chunk) {
        Ok(v) => v,
        Err(e) => {
            if cancelled() {
                return ExternalOutcome::Cancelled;
            }
            if invalid_stream {
                transport.invalidate(REASON_INVALID_STREAM);
            }
            return ExternalOutcome::Fallback(e);
        }
    };
    if cancelled() {
        return ExternalOutcome::Cancelled;
    }
    let raw_copy = raw.clone();
    match parse(raw, &engine_id, chunks) {
        Ok(value) => ExternalOutcome::Answered {
            value,
            raw: raw_copy,
            chunks,
            engine_id,
        },
        Err(e) => {
            transport.invalidate(REASON_INVALID_OUTPUT);
            ExternalOutcome::Fallback(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{send::Conversation, LocalDecider};
    use std::{
        io::{BufRead, BufReader, Write},
        path::PathBuf,
        process::{Command, Stdio},
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            Mutex,
        },
    };

    /// Deterministic in-memory transport for testing external decider behavior without models.
    struct MockTransport {
        active: AtomicBool,
        id: Mutex<String>,
        chunks: Mutex<Vec<Value>>,
        reply: Mutex<Option<Result<Value>>>,
        cancel_during_chunk: AtomicBool,
        invalidations: Mutex<Vec<String>>,
        requests: Mutex<Vec<Value>>,
    }

    impl MockTransport {
        fn new(id: &str, reply: Result<Value>) -> Arc<Self> {
            Arc::new(Self {
                active: AtomicBool::new(true),
                id: Mutex::new(id.to_owned()),
                chunks: Mutex::new(Vec::new()),
                reply: Mutex::new(Some(reply)),
                cancel_during_chunk: AtomicBool::new(false),
                invalidations: Mutex::new(Vec::new()),
                requests: Mutex::new(Vec::new()),
            })
        }
    }

    impl ExternalTransport for MockTransport {
        fn is_active(&self) -> bool {
            self.active.load(Ordering::Acquire)
        }
        fn current_id(&self) -> String {
            self.id.lock().unwrap().clone()
        }
        fn request(
            &self,
            data: Value,
            _timeout: Duration,
            cancelled: &dyn Fn() -> bool,
            chunk: &mut dyn FnMut(Value) -> Result<()>,
        ) -> Result<Value> {
            self.requests.lock().unwrap().push(data);
            for c in self.chunks.lock().unwrap().clone() {
                if cancelled() {
                    bail!("cancelled");
                }
                chunk(c)?;
                if self.cancel_during_chunk.load(Ordering::Acquire) {
                    bail!("cancelled mid-stream");
                }
            }
            if cancelled() {
                bail!("cancelled");
            }
            self.reply
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| Err(anyhow!("no mock reply configured")))
        }
        fn invalidate(&self, reason: &str) {
            self.invalidations.lock().unwrap().push(reason.to_owned());
        }
    }

    #[test]
    fn builtin_v8_and_v9_profiles_resolve_without_mutating_assets_and_validate_defaults() {
        let v8 = resolve_builtin(BUILTIN_V8, &json!({}), Precision::Bf16).unwrap();
        assert_eq!(v8.id, "v8");
        assert_eq!(v8.pick, Pick::new(DeciderModel::V8, Precision::Int4));
        assert_eq!(v8.warm_up, None);

        let v8_8 = resolve_builtin(BUILTIN_V8, &json!({"precision": "8bit", "warm_up": false}), Precision::Int4).unwrap();
        assert_eq!(v8_8.pick, Pick::new(DeciderModel::V8, Precision::Int8));
        assert_eq!(v8_8.warm_up, Some(false));

        let v9 = resolve_builtin(BUILTIN_V9, &json!({"warm_up": true}), Precision::Int8).unwrap();
        assert_eq!(v9.id, "v9");
        assert_eq!(v9.pick, Pick::new(DeciderModel::V9, Precision::Int8));
        assert_eq!(v9.warm_up, Some(true));

        assert!(resolve_builtin("v7", &json!({}), Precision::Int4).is_err());
        assert!(resolve_builtin(BUILTIN_V8, &json!("bad"), Precision::Int4).is_err());
        assert!(resolve_builtin(BUILTIN_V8, &json!({"precision": "2bit"}), Precision::Int4).is_err());
        assert!(resolve_builtin(BUILTIN_V9, &json!({"warm_up": "yes"}), Precision::Int4).is_err());
    }

    #[test]
    fn send_result_validation_accepts_valid_plain_and_ack_and_rejects_malformed() {
        let ok = parse_send_result(
            json!({
                "task": "send",
                "choice": "send",
                "probabilities": {"send": 0.8, "wait": 0.1, "not_for_heimdall": 0.1},
                "ack": "on_it",
                "input_tokens": 42
            }),
            "pkg:example.echo",
            2,
        )
        .unwrap();
        assert_eq!(ok.choice, Choice::Send);
        assert_eq!(ok.ack.as_deref(), Some("en_on_it"));
        assert_eq!(ok.input_tokens, 42);
        assert_eq!(ok.output["chunks"], 2);

        // Prefixed ack normalizes cleanly too.
        let ok_prefixed = parse_send_result(
            json!({
                "choice": "send",
                "probabilities": {"send": 0.9, "wait": 0.05, "not_for_heimdall": 0.05},
                "ack": "en_on_it"
            }),
            "pkg:example.echo",
            0,
        )
        .unwrap();
        assert_eq!(ok_prefixed.ack.as_deref(), Some("en_on_it"));

        // Reject ack when choice != send.
        assert!(parse_send_result(
            json!({
                "choice": "wait",
                "probabilities": {"send": 0.1, "wait": 0.8, "not_for_heimdall": 0.1},
                "ack": "on_it"
            }),
            "pkg:x",
            0
        )
        .is_err());

        // Reject unknown ack key (prevents arbitrary voicebank ID injection).
        assert!(parse_send_result(
            json!({
                "choice": "send",
                "probabilities": {"send": 0.9, "wait": 0.05, "not_for_heimdall": 0.05},
                "ack": "../../etc/passwd"
            }),
            "pkg:x",
            0
        )
        .is_err());

        // Reject probabilities not summing to 1, choice != argmax, missing key, wrong task echo.
        assert!(parse_send_result(
            json!({"choice": "send", "probabilities": {"send": 0.9, "wait": 0.5, "not_for_heimdall": 0.1}}),
            "pkg:x",
            0
        )
        .is_err());
        assert!(parse_send_result(
            json!({"choice": "wait", "probabilities": {"send": 0.9, "wait": 0.05, "not_for_heimdall": 0.05}}),
            "pkg:x",
            0
        )
        .is_err());
        assert!(parse_send_result(
            json!({"choice": "send", "probabilities": {"send": 0.9, "wait": 0.1}}),
            "pkg:x",
            0
        )
        .is_err());
        assert!(parse_send_result(
            json!({"task": "suggest", "choice": "send", "probabilities": {"send": 0.8, "wait": 0.1, "not_for_heimdall": 0.1}}),
            "pkg:x",
            0
        )
        .is_err());
    }

    #[test]
    fn command_suggest_and_tab_validators_enforce_exact_schemas() {
        let (answers, tokens) = parse_command_result(json!({
            "task": "command_check",
            "intent": "yes",
            "probabilities": {"yes": 0.85, "false_alarm": 0.1, "unsure": 0.05},
            "input_tokens": 17
        }))
        .unwrap();
        assert_eq!(tokens, 17);
        assert!(matches!(
            answers[..],
            [Answer::CommandIntent { intent: CommandIntent::Yes, .. }]
        ));
        assert!(parse_command_result(json!({
            "intent": "yes",
            "probabilities": {"yes": 0.2, "false_alarm": 0.7, "unsure": 0.1}
        }))
        .is_err());

        let sug = parse_suggest_result(
            json!({"choice": "yes", "probabilities": {"no": 0.2, "yes": 0.8}}),
            "pkg:s",
            1,
        )
        .unwrap();
        assert!(sug.choice && (sug.yes - 0.8).abs() < 1e-6);
        assert!(parse_suggest_result(
            json!({"choice": "maybe", "probabilities": {"no": 0.2, "yes": 0.8}}),
            "pkg:s",
            0
        )
        .is_err());

        let tab = parse_tab_result(
            json!({"choice": "tab_2", "probabilities": {"none": 0.05, "tab_1": 0.05, "tab_2": 0.9}}),
            2,
        )
        .unwrap();
        assert_eq!(tab.tab, Some(2));
        assert_eq!(tab.switch(), Some(2));
        assert!(parse_tab_result(
            json!({"choice": "tab_3", "probabilities": {"none": 0.05, "tab_1": 0.05, "tab_2": 0.9}}),
            2
        )
        .is_err());
    }

    #[test]
    fn external_local_decider_never_loads_legacy_when_external_answers_with_stream() {
        let transport = MockTransport::new(
            "pkg:example.custom",
            Ok(json!({
                "choice": "send",
                "probabilities": {"send": 0.9, "wait": 0.05, "not_for_heimdall": 0.05},
                "ack": "checking",
                "input_tokens": 12
            })),
        );
        *transport.chunks.lock().unwrap() = vec![
            json!({"stage": "encode", "progress": 0.5}),
            json!({"stage": "score", "progress": 0.9, "partial_choice": "send"}),
        ];
        let legacy_loads = Arc::new(AtomicUsize::new(0));
        let loads = legacy_loads.clone();
        let mut decider = LocalDecider::external_with_transport(
            transport.clone(),
            Arc::new(move || {
                loads.fetch_add(1, Ordering::AcqRel);
                bail!("heavyweight legacy should never be loaded while external succeeds")
            }),
        );
        let mut conv = Conversation::default();
        conv.append("User", "Check the build status please", true);
        let (fitted, pred) = decider
            .send_decision_interruptible(&conv.snapshot(), &AtomicUsize::new(0))
            .unwrap();
        assert_eq!(legacy_loads.load(Ordering::Acquire), 0);
        assert!(!decider.has_native());
        assert_eq!(pred.choice, Choice::Send);
        assert_eq!(pred.ack.as_deref(), Some("en_checking"));
        assert_eq!(pred.output["chunks"], 2);
        assert_eq!(fitted.request["task"], "send");
        assert_eq!(decider.command_runtime(), "engine:pkg:example.custom");
        assert!(transport.invalidations.lock().unwrap().is_empty());
    }

    #[test]
    fn invalid_output_and_invalid_chunk_call_invalidate_with_generic_reason_and_attempt_fallback() {
        // Invalid final output -> invalidate("invalid_decider_output") + lazy legacy fallback attempted.
        let transport = MockTransport::new(
            "pkg:example.bad",
            Ok(json!({"choice": "send", "probabilities": {"send": 2.0, "wait": 0.0, "not_for_heimdall": 0.0}})),
        );
        let legacy_loads = Arc::new(AtomicUsize::new(0));
        let loads = legacy_loads.clone();
        let mut decider = LocalDecider::external_with_transport(
            transport.clone(),
            Arc::new(move || {
                loads.fetch_add(1, Ordering::AcqRel);
                bail!("no legacy model in unit test")
            }),
        );
        let mut conv = Conversation::default();
        conv.append("User", "Hey check this", true);
        let err = decider
            .send_decision_interruptible(&conv.snapshot(), &AtomicUsize::new(0))
            .unwrap_err();
        assert!(err.to_string().contains("legacy fallback unavailable"));
        assert_eq!(legacy_loads.load(Ordering::Acquire), 1, "fallback was attempted");
        assert_eq!(*transport.invalidations.lock().unwrap(), [REASON_INVALID_OUTPUT]);

        // Invalid chunk -> invalidate("invalid_decider_stream") + lazy legacy fallback attempted.
        let transport2 = MockTransport::new(
            "pkg:example.badstream",
            Ok(json!({"choice": "wait", "probabilities": {"send": 0.1, "wait": 0.8, "not_for_heimdall": 0.1}})),
        );
        *transport2.chunks.lock().unwrap() = vec![json!({"progress": 1.5})];
        let legacy_loads2 = Arc::new(AtomicUsize::new(0));
        let loads2 = legacy_loads2.clone();
        let mut decider2 = LocalDecider::external_with_transport(
            transport2.clone(),
            Arc::new(move || {
                loads2.fetch_add(1, Ordering::AcqRel);
                bail!("no legacy model in unit test")
            }),
        );
        assert!(decider2
            .send_decision_interruptible(&conv.snapshot(), &AtomicUsize::new(0))
            .is_err());
        assert_eq!(legacy_loads2.load(Ordering::Acquire), 1);
        assert_eq!(*transport2.invalidations.lock().unwrap(), [REASON_INVALID_STREAM]);
    }

    #[test]
    fn cancellation_never_invalidates_and_never_falls_back_to_legacy() {
        let transport = MockTransport::new(
            "pkg:example.slow",
            Err(anyhow!("transport cancelled")),
        );
        let legacy_loads = Arc::new(AtomicUsize::new(0));
        let loads = legacy_loads.clone();
        let mut decider = LocalDecider::external_with_transport(
            transport.clone(),
            Arc::new(move || {
                loads.fetch_add(1, Ordering::AcqRel);
                bail!("must not fall back on cancel")
            }),
        );
        let mut conv = Conversation::default();
        conv.append("User", "Maybe check that later", true);
        let urgent = AtomicUsize::new(1);
        let err = decider
            .send_decision_interruptible(&conv.snapshot(), &urgent)
            .unwrap_err();
        assert!(err.to_string().contains("preempted"), "{err:#}");
        assert_eq!(legacy_loads.load(Ordering::Acquire), 0);
        assert!(transport.invalidations.lock().unwrap().is_empty());
        assert!(transport.requests.lock().unwrap().is_empty(), "preempted before calling engine");
    }

    #[test]
    fn transport_failure_attempts_legacy_fallback_without_invalidating_output() {
        let transport = MockTransport::new("pkg:example.crash", Err(anyhow!("process exited")));
        let legacy_loads = Arc::new(AtomicUsize::new(0));
        let loads = legacy_loads.clone();
        let mut decider = LocalDecider::external_with_transport(
            transport.clone(),
            Arc::new(move || {
                loads.fetch_add(1, Ordering::AcqRel);
                bail!("no legacy model")
            }),
        );
        let mut conv = Conversation::default();
        conv.append("User", "Check the logs", true);
        assert!(decider
            .send_decision_interruptible(&conv.snapshot(), &AtomicUsize::new(0))
            .is_err());
        assert_eq!(legacy_loads.load(Ordering::Acquire), 1);
        assert!(transport.invalidations.lock().unwrap().is_empty());
    }

    #[test]
    fn external_input_bounds_keep_newest_pending_and_trim_old_turns() {
        let mut conv = Conversation::default();
        for i in 0..200 {
            conv.append("User", &format!("old turn {i} {}", "padding ".repeat(40)), false);
        }
        conv.append("User", "newest pending sentence", true);
        let fitted = fit_send_request(&conv.snapshot(), &Names::default());
        assert!(fitted.dropped_turns > 0);
        assert!(!fitted.pending_truncated);
        assert_eq!(
            fitted.request["input"]["current"]["text"],
            "newest pending sentence"
        );
        assert!(fitted.request["input"]["turns"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["text"]
            .as_str()
            .unwrap()
            .contains("old turn 199"));
    }

    /// Drives the actual deterministic NDJSON v1 fixture script in `lab/engines-v1/decider/`
    /// over stdin/stdout (hello/ready, request/chunk/result, cancel, invalid output) with no model.
    #[test]
    fn deterministic_ndjson_fixture_handles_all_tasks_streaming_and_cancel() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../lab/engines-v1/decider/deterministic-package/bin/engine");
        assert!(fixture.is_file(), "missing fixture at {}", fixture.display());

        let mut child = Command::new("python3")
            .arg(&fixture)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn deterministic decider fixture");
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());

        let mut send_frame = |frame: Value| {
            let line = serde_json::to_string(&frame).unwrap();
            writeln!(stdin, "{line}").unwrap();
            stdin.flush().unwrap();
        };
        let mut read_frame = || -> Value {
            let mut line = String::new();
            let n = stdout.read_line(&mut line).unwrap();
            assert!(n > 0, "unexpected EOF from fixture");
            serde_json::from_str(&line).unwrap()
        };

        // 1. Handshake: hello -> ready with same capability.
        send_frame(json!({"v": 1, "id": "h1", "type": "hello", "data": {"capability": "decider"}}));
        let ready = read_frame();
        assert_eq!(ready["v"], 1);
        assert_eq!(ready["id"], "h1");
        assert_eq!(ready["type"], "ready");
        assert_eq!(ready["data"]["capability"], "decider");

        // 2. Streaming send request -> chunks + validated result with ack.
        let mut conv = Conversation::default();
        conv.append("User", "Please check the build [stream] [ack:on_it]", true);
        let fitted = fit_send_request(&conv.snapshot(), &Names::default());
        send_frame(json!({"v": 1, "id": "r1", "type": "request", "data": fitted.request}));
        let mut chunks = 0usize;
        let final_send = loop {
            let f = read_frame();
            assert_eq!(f["id"], "r1");
            if f["type"] == "chunk" {
                validate_chunk(TASK_SEND, &send_v3::PLAIN, &f["data"], chunks).unwrap();
                chunks += 1;
            } else {
                assert_eq!(f["type"], "result");
                break f["data"].clone();
            }
        };
        assert!(chunks >= 1, "expected at least one streamed chunk");
        let pred = parse_send_result(final_send, "pkg:example.decider.deterministic", chunks).unwrap();
        assert_eq!(pred.choice, Choice::Send);
        assert_eq!(pred.ack.as_deref(), Some("en_on_it"));

        // 3. command_check request.
        let cmd_input = crate::check_input("u1", "look at this", "idle");
        let cmd_req = fit_command_request(&cmd_input, CommandSelection::LookAtThis, &Names::default()).unwrap();
        send_frame(json!({"v": 1, "id": "r2", "type": "request", "data": cmd_req}));
        let cmd_res = read_frame();
        assert_eq!(cmd_res["type"], "result");
        let (answers, _) = parse_command_result(cmd_res["data"].clone()).unwrap();
        assert!(matches!(answers[..], [Answer::CommandIntent { intent: CommandIntent::Yes, .. }]));

        // 4. suggest request.
        let mut sug_conv = Conversation::default();
        sug_conv.append("User", "I saw a video I want to suggest", true);
        let sug_req = fit_suggest_request(&sug_conv.snapshot(), &Names::default()).request;
        send_frame(json!({"v": 1, "id": "r3", "type": "request", "data": sug_req}));
        let sug_res = read_frame();
        assert_eq!(sug_res["type"], "result");
        let sug = parse_suggest_result(sug_res["data"].clone(), "pkg:example.decider.deterministic", 0).unwrap();
        assert!(sug.choice);

        // 5. tab_switch request.
        let mut tab_conv = Conversation::default();
        tab_conv.append("User", "switch to the office map", true);
        let tabs = tabs::TabList {
            window_id: "w1".into(),
            active: 1,
            tabs: vec![
                tabs::Tab { id: "t1".into(), title: "Inbox".into(), url: "https://mail.example.com".into() },
                tabs::Tab { id: "t2".into(), title: "Office map".into(), url: "https://maps.example.com".into() },
            ],
        };
        let tab_req = fit_tab_request(&tab_conv.snapshot(), &tabs, &Names::default()).unwrap().request;
        send_frame(json!({"v": 1, "id": "r4", "type": "request", "data": tab_req}));
        let tab_res = read_frame();
        assert_eq!(tab_res["type"], "result");
        let tab_ans = parse_tab_result(tab_res["data"].clone(), 2).unwrap();
        assert_eq!(tab_ans.tab, Some(2));

        // 6. Cancel a slow request.
        let mut slow_conv = Conversation::default();
        slow_conv.append("User", "please wait [slow]", true);
        let slow_req = fit_send_request(&slow_conv.snapshot(), &Names::default()).request;
        send_frame(json!({"v": 1, "id": "r5", "type": "request", "data": slow_req}));
        send_frame(json!({"v": 1, "id": "r5", "type": "cancel", "data": {"id": "r5"}}));
        let cancel_reply = read_frame();
        assert_eq!(cancel_reply["id"], "r5");
        assert_eq!(cancel_reply["type"], "error");
        assert_eq!(cancel_reply["data"]["code"], "cancelled");

        // 7. Invalid output trigger is rejected by our strict validator.
        let mut bad_conv = Conversation::default();
        bad_conv.append("User", "[invalid_output]", true);
        let bad_req = fit_send_request(&bad_conv.snapshot(), &Names::default()).request;
        send_frame(json!({"v": 1, "id": "r6", "type": "request", "data": bad_req}));
        let bad_res = read_frame();
        assert_eq!(bad_res["type"], "result");
        assert!(parse_send_result(bad_res["data"].clone(), "pkg:example.decider.deterministic", 0).is_err());

        drop(stdin);
        let status = child.wait().unwrap();
        assert!(status.success(), "fixture exited cleanly on stdin EOF: {status}");
    }

    struct ManagerTransport(Arc<heimdall_engines::EngineManager>);

    impl ExternalTransport for ManagerTransport {
        fn is_active(&self) -> bool {
            self.0.active(heimdall_engines::Capability::Decider)
        }
        fn current_id(&self) -> String {
            self.0.current(heimdall_engines::Capability::Decider)
        }
        fn request(
            &self,
            data: Value,
            timeout: Duration,
            cancelled: &dyn Fn() -> bool,
            chunk: &mut dyn FnMut(Value) -> Result<()>,
        ) -> Result<Value> {
            self.0.request(
                heimdall_engines::Capability::Decider,
                data,
                timeout,
                cancelled,
                chunk,
            )
        }
        fn invalidate(&self, reason: &str) {
            self.0
                .invalidate(heimdall_engines::Capability::Decider, reason);
        }
    }

    /// End-to-end integration test with an isolated `heimdall_engines::EngineManager` against the
    /// real `lab/engines-v1/decider/` packages (deterministic external executable + `v8`/`v9` builtin profiles).
    #[test]
    fn engine_manager_discovers_runs_invalidates_and_switches_decider_packages_without_models() {
        let lab_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../lab/engines-v1/decider");
        let tmp = tempfile::tempdir().unwrap();
        let engines_dir = tmp.path().join("engines");

        // Copy deterministic external package.
        let det_dir = engines_dir.join("deterministic-package");
        std::fs::create_dir_all(det_dir.join("bin")).unwrap();
        std::fs::copy(
            lab_root.join("deterministic-package/manifest.json"),
            det_dir.join("manifest.json"),
        )
        .unwrap();
        let exec_dst = det_dir.join("bin/engine");
        std::fs::copy(
            lab_root.join("deterministic-package/bin/engine"),
            &exec_dst,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&exec_dst).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&exec_dst, perms).unwrap();
        }

        // Copy first-party builtin v8 and v9 manifests.
        for name in ["builtin-v8", "builtin-v9"] {
            let dst = engines_dir.join(name);
            std::fs::create_dir_all(&dst).unwrap();
            std::fs::copy(lab_root.join(name).join("manifest.json"), dst.join("manifest.json"))
                .unwrap();
        }

        let mgr = Arc::new(heimdall_engines::EngineManager::open(tmp.path()).unwrap());
        mgr.register_builtin(heimdall_engines::Capability::Decider, BUILTIN_V8);
        mgr.register_builtin(heimdall_engines::Capability::Decider, BUILTIN_V9);

        // Local selection approves and launches the deterministic external fixture.
        mgr.select(
            heimdall_engines::Capability::Decider,
            "pkg:example.decider.deterministic",
            true,
        )
        .unwrap();
        assert!(mgr.active(heimdall_engines::Capability::Decider));

        let legacy_loads = Arc::new(AtomicUsize::new(0));
        let loads = legacy_loads.clone();
        let mut decider = LocalDecider::external_with_transport(
            Arc::new(ManagerTransport(mgr.clone())),
            Arc::new(move || {
                loads.fetch_add(1, Ordering::AcqRel);
                bail!("no legacy model in test")
            }),
        );

        // 1. Streaming send with ack -> succeeds with zero legacy loads.
        let mut conv = Conversation::default();
        conv.append("User", "Please check the status [stream] [ack:on_it]", true);
        let (_, pred) = decider
            .send_decision_interruptible(&conv.snapshot(), &AtomicUsize::new(0))
            .unwrap();
        assert_eq!(pred.choice, Choice::Send);
        assert_eq!(pred.ack.as_deref(), Some("en_on_it"));
        assert!(pred.output["chunks"].as_u64().unwrap_or(0) >= 1);
        assert_eq!(legacy_loads.load(Ordering::Acquire), 0);

        // 2. Command check -> approved with zero legacy loads.
        let candidate = crate::CommandCandidate {
            source: "mic:primary".into(),
            trigger_ns: 1_000,
            phrase_guess: "look at this".into(),
            score: 0.9,
        };
        let cmd_res = decider.command_decision(candidate, &crate::check_input("u1", "look at this", "idle"));
        assert_eq!(cmd_res.approved, Some(CommandSelection::LookAtThis));
        assert_eq!(legacy_loads.load(Ordering::Acquire), 0);

        // 3. Suggest -> succeeds with zero legacy loads.
        let mut sug_conv = Conversation::default();
        sug_conv.append("User", "I saw a video I want to suggest", true);
        let (_, sug) = decider
            .suggest_decision_interruptible(&sug_conv.snapshot(), &AtomicUsize::new(0))
            .unwrap();
        assert!(sug.choice);
        assert_eq!(legacy_loads.load(Ordering::Acquire), 0);

        // 4. Tab switch -> succeeds with zero legacy loads.
        let mut tab_conv = Conversation::default();
        tab_conv.append("User", "switch to the office map", true);
        let list = tabs::TabList {
            window_id: "w1".into(),
            active: 1,
            tabs: vec![
                tabs::Tab { id: "1".into(), title: "Inbox".into(), url: "https://mail.example.com".into() },
                tabs::Tab { id: "2".into(), title: "Office map".into(), url: "https://maps.example.com".into() },
            ],
        };
        let (_, tab_ans) = decider
            .tab_decision_interruptible(&tab_conv.snapshot(), &list, &AtomicUsize::new(0))
            .unwrap();
        assert_eq!(tab_ans.tab, Some(2));
        assert_eq!(legacy_loads.load(Ordering::Acquire), 0);

        // 5. Invalid output -> host invalidates external engine, transitions to fallback, and tries legacy.
        let mut bad_conv = Conversation::default();
        bad_conv.append("User", "[invalid_output]", true);
        assert!(decider
            .send_decision_interruptible(&bad_conv.snapshot(), &AtomicUsize::new(0))
            .is_err());
        assert_eq!(legacy_loads.load(Ordering::Acquire), 1);
        assert!(!mgr.active(heimdall_engines::Capability::Decider));
        assert_eq!(mgr.state(heimdall_engines::Capability::Decider), "fallback");

        // 6. Builtin V8 and V9 profiles resolve in place without asset copies.
        mgr.select(heimdall_engines::Capability::Decider, "pkg:heimdall.decider.v8", true)
            .unwrap();
        assert!(!mgr.active(heimdall_engines::Capability::Decider));
        let (v8_id, v8_defaults) = mgr.builtin(heimdall_engines::Capability::Decider).unwrap();
        assert_eq!(v8_id, BUILTIN_V8);
        let v8_profile = resolve_builtin(&v8_id, &v8_defaults, Precision::Bf16).unwrap();
        assert_eq!(v8_profile.pick, Pick::new(DeciderModel::V8, Precision::Int4));

        mgr.select(heimdall_engines::Capability::Decider, "pkg:heimdall.decider.v9", true)
            .unwrap();
        let (v9_id, v9_defaults) = mgr.builtin(heimdall_engines::Capability::Decider).unwrap();
        assert_eq!(v9_id, BUILTIN_V9);
        let v9_profile = resolve_builtin(&v9_id, &v9_defaults, Precision::Int4).unwrap();
        assert_eq!(v9_profile.pick.model, DeciderModel::V9);
        assert_eq!(v9_profile.warm_up, Some(true));

        // 7. Return to legacy.
        mgr.select(heimdall_engines::Capability::Decider, "legacy", true)
            .unwrap();
        assert_eq!(mgr.current(heimdall_engines::Capability::Decider), "legacy");
        assert!(!mgr.active(heimdall_engines::Capability::Decider));
        assert!(mgr.builtin(heimdall_engines::Capability::Decider).is_none());
    }
}
