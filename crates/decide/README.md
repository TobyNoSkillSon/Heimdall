# decide

The public app uses Decider V13, an INT8 mmBERT encoder with decision heads. Setup downloads its weights
to `decide/d1/mmbert-heimdall-v13` under the model root. The bundle supplies `libd1v13_engine.dylib`,
`libmmbert_nax.dylib` and `mmbert_nax.metallib` under `decide/runtime-v13/`.

See [decision-chain.md](../../docs/decision-chain.md) for wake and command handling. The runtime sources are in
`engine-v5/nax/` (feature `v13`). The parent directory also contains the older MLX engine.

## Files

| file | what it holds |
|---|---|
| `src/lib.rs` | `LocalDecider` (`load`, `load_pick`, `send_decision_interruptible`, `suggest_decision_interruptible`, `command_decision_at`), `DecisionInput`, `Turn`, `Question`, `Answer`, limits (`MAX_CONTEXT` = 20 turns) |
| `src/d1.rs` | `engine_path` selects the runtime by model folder. `DEFAULT_LIBRARY` and `DEFAULT_MODEL` are legacy V5 engine and V6 model paths. |
| `src/send.rs` | `Conversation`, `Snapshot`, `WINDOW` (2,000 tokens), `WINDOW_V9` (3,584, V9's state alone), `Window` (how the loaded decider's requests are fitted), `Trigger`, `explicit_trigger`, `addressed_by_name`, the call rules (`CALL_ACTIVE_NS`, `CALL_NOT_FOR`, `farewell`, `off_call`, `says_back`), `d1_gate` and `NEAR_TIE` |
| `src/send_v3.rs` | the wake question (`questions/dispatch-v5.json`), its fit (`fit_v5`) and parse (`parse_v5`), `Generation` |
| `src/suggest.rs` | the suggest question (`questions/suggest-v5.json`) |
| `src/tabs.rs` | the `tab_switch` question over Ego Lite's open tabs, its parse and the switch (`switch_to`); asked only of a decider whose `DeciderModel::reads_tabs` is true (none shipped). Data: `lab/decider-tabs` |
| `src/command.rs` | `CommandCandidate`, `CommandIntent`, `CommandSelection`, `command_chain_at`, `COMMAND_POLICY` |
| `src/precision.rs` | Model and precision choices, folder names and fallback rules. Public V13 has no automatic fallback to V9 or V8. |
| `src/names.rs` | the configured assistant and user names in the context header and the wake spotter |
| `src/archive.rs` | `TrainingArchive`, `ArchiveSink`: the append-only decision archive |
| `src/bin/heimdall-send-replay.rs` | replays the production send path on a JSONL export (arguments `LIBRARY MODEL PROJECTOR 2000`); opens no profile |
| `src/bin/heimdall-command-replay.rs` | replays command decisions on a JSONL export |
| `questions/` | `dispatch-v5.json` (the wake), `suggest-v5.json`, `dispatch-v3.json` (read only by `crates/voicebank/src/acks.rs` for the acknowledgement-line check) |
| `scripts/runtime-v13.lock.json` | Public runtime file sizes and hashes. Setup pins the model in `crates/app/src/model_downloads.lock.json`. |

`src/lib.rs` also compiles `crates/speak/src/gpu_recovery.rs` in through `#[path]`; the crate has no workspace
dependencies in `Cargo.toml`.

## Earlier engines

V9 was an earlier mmBERT checkpoint. `tests/v9_load.rs` covers its load path. V5 through V8 used LiquidAI
d1-2B and the [MLX engine](engine-v5/README.md). Their question templates, test fixtures and runtime locks
remain useful for compatibility checks. See [model provenance](docs/MODELS.md).

## Tests

- `cargo test -p decide` (the full check runs it under `cargo nextest run -p decide`): no model is loaded.
- Model tests are ignored by default and run one at a time, loading the specified checkpoint from `models/decide`:
  `cargo nextest run -p decide --run-ignored only <name>`. Their ignore reasons start with `model:` or `lab:` or say
  what they load.
  - `tests/v6_load.rs` (`v6_loads`): the app's load path on five sentences; `HEIMDALL_V6_PICK=16bit|8bit|4bit`,
    default 4-bit.
  - `tests/v5_rows.rs` (`v5_rows`): V5 against labelled rows; needs `HEIMDALL_V5_ROWS` pointing at a `test.jsonl`.
  - `tests/models.rs` and the ignored tests in `src/d1.rs`: V6 16-bit on the engine; the `lab:` ones also need
    `HEIMDALL_D1_LIBRARY` set to a freshly built dylib.
- `tests/api.rs`, `tests/names_parity.rs`: no model.

## See also

- [docs/decision-chain.md](../../docs/decision-chain.md): wake, calls, commands, barge-in, labels and evidence
- [docs/suggester.md](../../docs/suggester.md): the suggest question and cards
- [docs/settings.md](../../docs/settings.md): `decider_model`, `decider_precision`
- [docs/models.md](../../docs/models.md): the decider's files, sizes and sources
- [engine-v5/README.md](engine-v5/README.md): legacy MLX runtime
