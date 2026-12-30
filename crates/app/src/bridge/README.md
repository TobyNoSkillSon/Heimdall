# bridge: the app's agent glue

In the public build, `startup.rs` selects `Adapter::Relay`. T3 Code runs the agent thread. The bridge handles
typed input, notices, the window feed and speech. `crates/agent` provides the delivery ledger and MCP host.
Pi startup, provider checks, session files and compaction fallback below apply only to the legacy built-in agent.

Read this when: you want to find the file that owns an agent-side behaviour in the app (a tool, speech timing, typed
messages, the Agent window feed, startup context, compaction fallback), or run the bridge's tests.
Code: `crates/app/src/bridge/`; tests in `crates/app/src/bridge/tests/`, declared at the foot of `mod.rs`.

## Files

| File | Owns |
|---|---|
| `mod.rs` | `Command` (everything sent to the agent thread), transport-image referencing, dry-run settling, test hooks |
| `supervisor.rs` | `AgentRuntime`: the agent thread, its command channel, restarts and shutdown; Agent off lets a running compaction or state-writing tool call finish first (`Stopping`); emergency mode's detection and held turns; island card actions (`AgentNoticeAction`) |
| `startup.rs` | `open`: the active session, pending reloads, the start context (catch-up of up to 30 min, reload reason, restart message), the compaction policy and idle maintenance, process ownership (`record_process_ownership`), the provider check, `background_calls_allowed` |
| `tools.rs` | `Tools` and `agent::mcp::ToolHost`: every MCP tool the agent calls (screen, archive, island, speech, drawing, T3, settings); `window_action`, `notice_action`, `notice`, `reload`; the agent's quota frames feed `background_gate`; `stop_pressed` (the island's speech Stop) |
| `delivery.rs` | typed sends (`validate_message`: empty or over 1 MiB is refused), outbox notices, `notice_outcome(s)`, agent state published to the window and island |
| `window.rs` | the Agent window feed: session history on open, then each streamed entry |
| `adapters.rs` | harness adapters: the public relay, the dry-run logger, the unavailable stand-in, the recording adapter that archives each payload before transport |
| `health.rs` | agent health copy, de-duplicated, never raw transport errors |
| `intent.rs` | the durable menu and file stop intent |
| `compaction_fallback.rs` | when Pi's compaction fails (spent quota or credit, refused sign-in, history too long), Heimdall writes the summary itself on the next model whose window holds it, never the provider that just failed; a last-resort cut keeps the newest turns |
| `compaction_hold.rs` | when Heimdall may start a compaction of its own: held after a failed one until a reply succeeds, backed off after one that died with Pi |
| `typed_arrival.rs` | a typed message arriving (Agent window, island composer, a drop on the notch): speech stops, the wake sound plays, then the speech gate may acknowledge it like a spoken wake |
| `speech_gate.rs` | the one place that decides whether, when and what plays (30 Nov): the main voice's rules for every line (agent speech, persona, final replies, held lines, the wake sound, acks), the one ack chooser for spoken and typed messages, and the `speech_line` journal (one record per play or skip) |
| `speech.rs` | the lazy synthesizer (`LazySynth`), voice-speed sample, delivery-gated speech output, level tap; the call-voice hook (night 1130): only a listened guest's voice, still open after `GUEST_CUT_AFTER` (0.4 s) while Heimdall is audible, stops it, holding nothing for later |
| `speech_policy.rs` | when Heimdall makes a sound: the wake sound on a spoken wake; a call holds nothing since night 1127 (every line is said at once, nothing is replayed after a call); a line held for the user's silence is said only within `HELD_FOR` (60 s); call voice at `CALL_VOICE_GAIN` (half); `ask` cards are silent |
| `hold.rs` | the user's turn on the microphone, the same in a call and out of one (night 1127): a line that would start while the user talks is skipped for the rest of that reply, shown as one growing island line, and the agent is told once; after a decider send the user's turn stays open until it has really ended, and every line waits meanwhile (silent send, [decision-chain.md](../../../../docs/decision-chain.md#silent-send)) |
| `call_interrupt.rs` | who may interrupt Heimdall on a call: only the listened guest the tracker names (not an unnamed or another named voice, the user, Heimdall's echo, noise or no verdict; night 1130) |
| `echo_cancel.rs` | when Apple's echo cancellation runs: speaker output only, while speech or an acknowledgement is queued, playing or within `ECHO_CANCEL_TAIL` (3 s) of its end |
| `unread.rs` | replies shown as text that the user has probably not read yet (`WPM` 200 plus 2 s, an estimate): a newer reply keeps them in the pull-down (at most three) and the agent is told once (`unheard-speech:unread`) |
| `voice_preview.rs` | Speaking ▸ Voice: a clicked voice's sample, cached per voice in `<data>/voice-samples/`; never over the user or a reply; a newer click stops the last |
| `questions.rs` | voice answers to `ask` cards: the user's speech while a card is up, judged by the decider; fillers, asides and other speakers never answer; guarded T3 confirmations stay click-only |
| `ask_voice.rs` | a spoken choice read against the card's options: a number, a list ("1 and 3", "both"), an ordinal or the exact label |

Interface: `bridge::{AgentRuntime, Tools, Command}` and the helpers `pipeline/` and `mcp_*` call
(`archive_screenshot_action`, `notice_outcome(s)`, `window_problem`, `agent_thinking`, `LazySynth`, `SampleVoice`).

## Tests

- `cargo nextest run -p app -E 'test(/^bridge::/)'` selects bridge tests. Legacy tests use a fake Pi
  (`crates/agent/tests/fixtures/mock-adapter.py`).
- `pi_supervisor_tests::joined_loop_guard_aborts_turn_journals_once_and_keeps_pi_session` is timing-sensitive and can
  miss its deadline on a loaded Mac.
- Ignored lab tests run the real pinned Pi (`live_pi_smoke`, `HEIMDALL_PI_SMOKE_DATA`) or OpenCode
  (`opencode_start_lab`, `HEIMDALL_OPENCODE_LAB`); see their module docs. Run with `-- --ignored`.

## Behaviour lives in

- [crates/agent/README.md](../../../agent/README.md): delivery, starts, Stop, compaction, recovery, process ownership
- [docs/agent-window.md](../../../../docs/agent-window.md): the Agent window and island card contract
- [docs/resilience.md](../../../../docs/resilience.md): Agent off, failures and recovery
- [docs/emergency.md](../../../../docs/emergency.md): emergency mode
- [docs/models.md](../../../../docs/models.md): providers, budgets and quotas
- [docs/decision-chain.md](../../../../docs/decision-chain.md): the decider, barge-in and voice answers

## See also

- [crates/app/README.md](../../README.md): the app crate's map
- [docs/mcp.md](../../../../docs/mcp.md): the agent's tools
