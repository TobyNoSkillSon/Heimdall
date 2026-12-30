# Decider Engine Adapter (`decider`)

Public 0.2.5 uses Decider V13 for the standard [decision chain](../decision-chain.md). The optional manifest IDs below describe adapter profiles.

Heimdall's `decider` capability routes wake (`send`), screen-command (`command_check`), offer-card (`suggest`), and browser-tab (`tab_switch`) decisions through the shared `heimdall-engines` catalog (contract v1) while keeping all host safety gates, legacy settings, and native fast paths intact.

- **Capability key:** `decider`
- **Settings item ID:** `engine.decider`
- **Reserved legacy option:** `legacy` (uses `settings.decider_model` and `settings.decider_precision` as before)
- **External option IDs:** `pkg:<manifest id>`
- **Public default:** Decider V13 W8A8. The older profile IDs below require separate assets and are outside the first-run download.

## Runtime Switching and Lazy Legacy Loading

- Switching between `legacy`, built-in profiles (`v8`, `v9`), and external packages (`pkg:<id>`) takes effect on the decider owner thread without restarting Heimdall.
- When an external decider package is active (`heimdall_engines::active(Capability::Decider) == true`), the owner thread installs a lightweight external wrapper (`LocalDecider::external_with_transport`) and **does not** load the heavyweight native MLX engine.
- Switching from a native decider to an external decider drops the native MLX instance immediately so its memory is freed.
- Changing legacy `decider_model` / `decider_precision` settings while an external engine or built-in profile is active updates the saved legacy choice without loading the native model.
- If an active external decider fails (transport error) or returns invalid output/chunks, the adapter lazily loads the legacy native engine on demand (with the watchdog's normal load and cold allowances) to answer the decision, **unless** the request was cancelled/preempted.

## First-Party Built-in Providers (`v8`, `v9`)

First-party profile manifests may replace `"executable"` with `"builtin": "v8"` or `"builtin": "v9"` (registered under `Capability::Decider` at app startup). Built-in profiles resolve their weights in place from `models/decide` with zero asset copies and never overwrite the legacy settings stored behind `legacy`.

Local manifest `"defaults"` (never sent on the settings wire):

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `precision` | `"4bit" \| "8bit" \| "16bit"` | `"4bit"` for `v8`; host setting for `v9` | Requested precision resolved through `decide::precision::resolve` |
| `warm_up` | `boolean` | `false` for `v8`; `true` for `v9` | Overrides whether a throwaway warm-up decision runs at load |

Example manifests live at `lab/engines-v1/decider/builtin-v8/manifest.json` and `lab/engines-v1/decider/builtin-v9/manifest.json`.

## Wire Protocol (UTF-8 NDJSON v1)

External executables communicate over private stdin/stdout (one persistent process per active package, no shell invocation). Each line is a JSON object `{"v": 1, "id": "<string>", "type": "<type>", "data": {...}}`.

1. **Handshake:** Host sends `{"v":1,"id":"...","type":"hello","data":{"capability":"decider"}}`. Engine replies `{"v":1,"id":"<same>","type":"ready","data":{"capability":"decider"}}`.
2. **Inference:** Host sends `type: "request"` with `data` matching one of the four task schemas below. Engine replies with zero or more `type: "chunk"` frames followed by one `type: "result"` or `type: "error"` frame bearing the same `id`.
3. **Cancellation:** Host sends `type: "cancel"` naming the in-flight request `id`. Engine stops work and emits no late `result`.

External deciders are architecture-independent: they receive structured text turns rather than d1-2B or mmBERT prompt templates, tokenizers, or tensor layouts.

## Request and Result Schemas (`schema: 1`)

Every request `data` object has `{"schema": 1, "task": "<task>", "input": {...}}`. Inputs are bounded to at most 16,384 UTF-8 text bytes (newest pending speech and newest turns preserved first); audio waveforms, images, file paths, and raw internal observations are never sent.

Common response rules across all tasks:
- `data` must be a JSON object. If `"task"` is echoed, it must match the requested task.
- `"probabilities"` must contain the exact option keys for that task, each finite in `[0.0, 1.0]`, summing to `1.0 ± 0.001`.
- The chosen label (`"choice"` or `"intent"`) must be an argmax (`p[chosen] >= p[other] - 1e-6`).
- `"input_tokens"` is optional (defaults to `0`; if present, non-negative integer `<= 1_000_000`).

### 1. `send`

Request `input`:
```json
{
  "assistant_name": "Heimdall",
  "user_name": "User",
  "agent_state": "idle",
  "turns": [{"speaker": "User", "text": "..."}],
  "pending": [{"speaker": "User", "text": "..."}],
  "current": {"speaker": "User", "text": "..."},
  "ack_options": ["checking", "on_it", "..."]
}
```

Result `data`:
```json
{
  "task": "send",
  "choice": "send",
  "probabilities": {"send": 0.9, "wait": 0.05, "not_for_heimdall": 0.05},
  "ack": "on_it",
  "input_tokens": 42
}
```
- `"choice"`: `"send" | "wait" | "not_for_heimdall"`.
- `"ack"`: optional string or `null`. Allowed **only** when `"choice" == "send"`. Must match an allowlisted v5 ack key from `ack_options` (with or without `en_` prefix); normalized to `en_<key>`.

### 2. `command_check`

Request `input`:
```json
{
  "assistant_name": "Heimdall",
  "user_name": "User",
  "command": "look_at_this",
  "question": "Did the user, right now, ask Heimdall to look at their screen?",
  "utterance_id": "u1",
  "is_final": true,
  "current": {"speaker": "User", "text": "look at this"},
  "turns": [{"speaker": "User", "text": "..."}],
  "pending": [{"speaker": "User", "text": "..."}],
  "options": ["yes", "false_alarm", "unsure"]
}
```

Result `data`:
```json
{
  "task": "command_check",
  "intent": "yes",
  "probabilities": {"yes": 0.9, "false_alarm": 0.05, "unsure": 0.05},
  "input_tokens": 18
}
```
- `"intent"`: `"yes" | "false_alarm" | "unsure"`.

### 3. `suggest`

Request `input`:
```json
{
  "assistant_name": "Heimdall",
  "user_name": "User",
  "agent_state": "idle",
  "turns": [{"speaker": "User", "text": "..."}],
  "pending": [{"speaker": "User", "text": "..."}],
  "current": {"speaker": "User", "text": "..."},
  "options": ["no", "yes"]
}
```

Result `data`:
```json
{
  "task": "suggest",
  "choice": "yes",
  "probabilities": {"no": 0.15, "yes": 0.85},
  "input_tokens": 24
}
```
- `"choice"`: `"no" | "yes"`.

### 4. `tab_switch`

Request `input`:
```json
{
  "assistant_name": "Heimdall",
  "user_name": "User",
  "agent_state": "idle",
  "turns": [{"speaker": "User", "text": "..."}],
  "pending": [{"speaker": "User", "text": "..."}],
  "current": {"speaker": "User", "text": "..."},
  "active_tab": 1,
  "tabs": [
    {"key": "tab_1", "title": "Inbox", "site": "mail.example.com"},
    {"key": "tab_2", "title": "Office map", "site": "maps.example.com"}
  ]
}
```
At most 9 tabs (`tab_1`..`tab_9`) are offered; tab IDs, full URLs/query strings, and page contents are never sent.

Result `data`:
```json
{
  "task": "tab_switch",
  "choice": "tab_2",
  "probabilities": {"none": 0.05, "tab_1": 0.05, "tab_2": 0.9},
  "input_tokens": 30
}
```
- `"choice"`: `"none"` or `"tab_1"`..`"tab_N"` where `N = tabs.len()`.

## Streaming (`chunk`) Rules

An engine may emit up to `64` `chunk` frames per request, each at most `4,096` serialized bytes. Every chunk's `data` must be a JSON object. Optional validated fields:
- `"task"`: must match the active task if present.
- `"stage"`: string `<= 64` bytes.
- `"progress"`: finite number in `[0.0, 1.0]`.
- `"partial_choice"`: must be a valid option label for the active task.
- `"probabilities"`: object mapping valid option labels for the active task to finite numbers in `[0.0, 1.0]`.

Partial chunks never trigger wakes, commands, suggestions, or tab switches; only the final validated `result` is acted on.

## Validation, Cancellation, and Safety Guarantees

- **Host safety gates stay authoritative:** `d1_gate`, `user_voice_known`, `persona_on`, `own_audio`, `card_verdict`, guest suppression, and `CommandDecision` checks (the user's microphone only, finite score, `approved = None` unless `yes`) always run on the host after the decider answers.
- **Invalidation:** Invalid final results call `heimdall_engines::invalidate(Capability::Decider, "invalid_decider_output")`; invalid chunks call `heimdall_engines::invalidate(Capability::Decider, "invalid_decider_stream")`. Only generic reason codes are sent—never prompts, user text, file paths, or raw errors.
- **Cancellation:** Preemption (`urgent > 0` for background sends/suggests/tabs) or owner shutdown cancels the in-flight request, returns a `"preempted"` error, never calls `invalidate`, and never falls back to legacy.
- **Fail closed:** If both the external decider and the legacy fallback fail, the error is surfaced and no wake or command is approved.
