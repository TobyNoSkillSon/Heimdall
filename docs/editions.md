# Editions: public, personal and t3

Heimdall builds as two editions from one source tree. The public edition, Heimdall Alpha, is the release for other
people's Macs: one built-in voice, no Python, large models downloaded on first run. The personal edition is the
owner's build, with every model bundled and a few features of its own.

Read this when: you want to know what a build contains, add or gate an edition-specific feature, change what the
public bundle may hold, or build a test fixture.
Code: `crates/app/src/edition.rs` (`edition::PUBLIC`, `NAME`, `BUNDLE_ID`, `VERSION`), `scripts/bundle.sh`,
`scripts/bundle_models.py`, `scripts/check_public_bundle.py`.

## What each edition is

| | Public | Personal |
|---|---|---|
| Build | `scripts/bundle.sh` (the default) or `--edition public` | `scripts/bundle.sh --edition personal` |
| Output | `dist/public/Heimdall Alpha.app` | `dist/Heimdall.app` |
| Name, bundle ID | Heimdall Alpha, `com.tobynoskillson.heimdall` (`heimdall_home::PUBLIC_ID`) | Heimdall, `dev.heimdall.app` (`heimdall_home::PERSONAL_ID`) |
| Cargo | `--no-default-features --features app/public,app/relay-only` (from 0.2; `bundle.sh --legacy-agent` drops `relay-only`) | default features (`friends`): plain `cargo build`, `cargo test` |
| Built-in voice | Phonon S only | Drama 3 (default), Supertonic, Phonon S |
| Models | small ones bundled; the rest download on first run ([models.md](models.md)) | all bundled |
| Python | none | the Drama 3 voice runtime |
| Info.plist `HeimdallEdition` | `public` | `personal` |
| Info.plist `HeimdallAgent` | `relay` (`builtin` with `--legacy-agent`) | `builtin` |
| Agent | the T3 Code relay thread only (from 0.2) | Pi, the providers, the engine or the relay |
| `Contents/Resources/docs` | `docs/` as committed, with crate READMEs and `islands/` docs at their repository paths | the same, plus `docs/personal/` |
| `Contents/Resources/skills` | `skills/public`, `skills/shared` | the same |
| Updates | in-app updater ([updates.md](updates.md)), off in this alpha: Homebrew or a new download | none |
| Signing identity | `HEIMDALL_PUBLIC_SIGN_IDENTITY` or `heimdall.publicSigningIdentity`, else the personal one | `HEIMDALL_SIGN_IDENTITY` or `heimdall.signingIdentity` |

- `app/public` turns on `agent/public`, `listen/public`, `t3/public` and `ui/public`, and leaves out `friends`, so iroh
  is not built. `agent/public` turns on `heimdall-emergency/public`.
- Both editions share one version, the workspace's (`Cargo.toml` `[workspace.package]`).
- Each edition has its own Keychain item names (public items start with "Heimdall Alpha"), its own pointer folder
  ([home.md](home.md)) and its own permission grants, so the two never read each other's keys or profile on one Mac.
- The log line after `Heimdall diagnostics started …` reads `Heimdall edition: <name>`.
- Docs ship inside the app, so `scripts/bundle.sh` refuses to build with uncommitted changes under `docs/`. The agent's
  prompt names the bundled `docs/connectors.md` (`connectors_doc` in `crates/agent/src/harness.rs`) and the docs
  folder (`docs_dir`), whose `README.md` is the index.
- The agent's prompt and skills are the same general text in both editions. What one user's install has, and their own
  rules and skills, come from their data folder at runtime ([skills.md](skills.md), "Two layers").

## Gate a feature by edition

1. In the app crate, branch on `edition::PUBLIC` (a `const bool`). In another crate, add a `public = []` feature to its
   `Cargo.toml`, add it to `app`'s `public` list, and use `cfg(feature = "public")`.
2. Keep the public path compiling and tested: the check script runs the edition tests again with the public feature
   (the `public-edition` step; [contributing.md](contributing.md)).
3. If the feature adds bundled files, decide in `scripts/bundle_models.py` (models) or `scripts/bundle.sh` (other
   resources) whether the public bundle takes them.
4. Check: `scripts/bundle.sh --edition public` passes `scripts/check_public_bundle.py`.

## What the public edition changes

| Area | Public edition | Where |
|---|---|---|
| Voice | Phonon S. A saved Drama 3 or Supertonic choice speaks with Phonon S; the voice-bank fill does not start | `crates/app/src/speech_voice.rs`, `voice_bank.rs` |
| Speaking menu | Drama 3 only where its model is installed; Supertonic only while it is the saved choice | `crates/ui/src/mac/speaking_menu.rs` |
| Turn detection | the stock Smart Turn on the CPU (`turn_backend` default `cpu`) | `crates/app/src/settings.rs` |
| Agent prompt, task prompt and compaction text | the general text, as in the personal edition | `crates/agent/prompt/` |
| Islands planner prompt | the public version | `crates/app/prompt/public/` |
| Speech vocabulary | a short generic list | `crates/listen/src/public-vocabulary.json` |
| Agent model, background model, pre-added models | nothing chosen until Setup or the menu picks one | `AgentModel::Unchosen`, `BackgroundModel::default` |
| Pi's working folder | the home folder the user picks; Heimdall's files in `<home>/.heimdall` | [home.md](home.md) |
| No-prompt harness setup | asked once in Setup (`harness_autonomy`); nothing changes until Set Up | [harness-autonomy.md](harness-autonomy.md) |
| Arsenal | offered in Setup; when chosen, the path saved in `arsenal_mcp` is registered as the `arsenal` MCP server per session by `crates/agent/runtime/arsenal.mjs` | [setup.md](setup.md) |
| Bug reports | the `report-bug` skill offers to file a GitHub issue through the user's own `gh`, only with their yes | `skills/public/report-bug/SKILL.md` |
| Approval grants | on, as in the personal edition, without the transcript prune's grant (it checks one user's own archive) | `crates/emergency-cli/src/grants.rs`, `crates/agent/src/mcp_contract.rs` |
| Personas | not in this edition (personal only) | `cfg(not(feature = "public"))` |
| Personal-only features | compiled out or never started; `mcp_contract.rs` marks personal-only tools | `cfg(feature = "public")`, `edition::PUBLIC` |

## What the public bundle may contain

`scripts/check_public_bundle.py`, run by `scripts/bundle.sh` for every public build, fails the bundle when:

- any `.py` or `.pyc` file, Python executable, `site-packages` folder or script whose `#!` names Python is inside;
- any Mach-O file loads a library outside macOS (`/System/Library`, `/usr/lib`) and the bundle, or searches `@rpath`
  outside them;
- a Drama 3, Supertonic or tuned Smart Turn asset is in its models;
- `HeimdallEdition` is not `public`;
- any file names the build machine's home folder. `scripts/bundle.sh` remaps it to `/build` with
  `--remap-path-prefix` and `-ffile-prefix-map`.

## Runners

Every runner is native code inside the app; nothing else is installed on the user's Mac.

| Part | Runner | Language |
|---|---|---|
| Speech to text (Parakeet) | Core ML, plus Heimdall's Metal encoder | Rust, Metal |
| Voice activity (Silero), Smart Turn, speech separation | ONNX Runtime, linked in | Rust |
| Decider | `libd1v5_engine.dylib` and `mlx.metallib` | Rust, MLX, Metal |
| Speakers (diarization, voice ID) | `heimdall-speakers-worker` (ggml, ONNX) | Rust, C++ |
| Voice (Phonon S) | in process | Rust |
| Memory search (EmbeddingGemma 2) | `heimdall-embedding-worker` (MLX Swift) | Swift, Metal |
| Agent (Pi) | bundled Node 26.8.1 running Pi 1.4.0 (`crates/agent/runtime/`) | JavaScript |
| Emergency cover CLI | `heimdall-emergency` | Rust |
| Islands | `FloatingIslands.app`, the `islands` CLI | Rust |
| Built-in engine | `heimdall-splash` and its native engine ([inference-engine.md](inference-engine.md)) | Rust, Objective-C++, Metal |

## Build a test fixture

`scripts/bundle.sh --test-fixture` builds the public edition ad-hoc signed, with an empty models manifest and
`HeimdallTestFixture` in its Info.plist, into `dist/test-fixture/Heimdall Alpha.app`. It needs no certificate and no
`models/` folder, so a clean checkout can build what the VM tests install. Listening, the decider, speakers, memory
search and the voice cannot run in it. `scripts/package_release.sh` refuses a fixture, an ad-hoc signature and a bundle
without models.

## Known limits of the public edition

- The app is not notarised; a release needs a Developer ID certificate for that.
- Delegation needs T3 Code; without it the T3 tools answer `T3_UNAVAILABLE` ([t3-orchestration.md](t3-orchestration.md)).
- Phonon S speaks English only, and the decider's language guess covers English and Polish.
- The memory-search reranker downloads at first run, like the other large models; without it search keeps embedding
  order ([chunk-index.md](chunk-index.md)).
- The built-in engine is off by default, and its sizes in `crates/app/config/inference-engine.json` are tuned for a
  128 GB Mac.
- The speaker label for the Mac's owner is a fixed internal name that the decider was trained on; the public prompt
  tells the agent it is a label. Several tool descriptions and decider questions use the same name.
- "Support the Developer…" in the menu opens the developer's website.

## The parts of t3native (t3pub/edition, 28 Nov 2026)

The public edition becomes the T3-based one as an ordinary update, so `t3native` is three features and the public
edition takes only the first.

| Part | Feature | Constant (app `edition::`, ui crate root) | What it is |
|---|---|---|---|
| (a) | `relay-only` | `RELAY_ONLY` | the agent is the T3 relay thread, always: no Pi process, no Node/Pi runtime, no Splash engine, no API providers or keys; the journal is the conversation record; Setup without Providers and with Connect T3 Code third and required; menu without Engine, Agent and Model listing T3's models and accounts |
| (b) | `t3-identity` | `T3_IDENTITY` | Heimdall T3's own name, app ID `dev.heimdall.t3app`, folder, pointer, Keychain names, T3 pairing, MCP name `heimdall_t3` |
| (c) | `t3-coexist` | `COEXIST` | beside another Heimdall on the Mac: one listener (`listener_guard.rs`, `t3::quiet`), the daily owner of phone and hook (`t3native_daily.rs`), the switchover (`takeover.rs`, `t3native_secrets.rs`, the shared Drama 3 link, the gaze import) |
| whole | `t3native` | `T3_EDITION` | personal + (a) + (b) + (c), and Heimdall T3's own personal features (hand motions) |

- Builds: personal (none of them), Heimdall T3 (`t3native`), public (`public` + `relay-only`, the release from 0.2),
  public as alpha.2 (`public`, `bundle.sh --legacy-agent`). `edition.rs` refuses `public` with (b), (c) or
  `t3native`, and (b) or (c) without `t3native`.
- The public relay-only build keeps Heimdall Alpha's identity: name, `com.tobynoskillson.heimdall`, `~/.heimdall`,
  its pointer folder, "Heimdall Alpha …" Keychain names, MCP server `heimdall`. Personal-only features stay out as
  before (`not(feature = "public")`).
- Each site that was `t3native` names its part; the classification is in `lab/public-t3/classification.tsv`. Under
  the personal build none is on and under `t3native` all three are, so the split changes neither.
- The public relay-only bundle has no `agent-runtime`, `heimdall-splash`, `splash/` or `inference-engine.json`;
  `scripts/check_public_bundle.py` refuses one that has (`HeimdallAgent` must be `relay`).
- First launch over an alpha.2 profile (`crates/app/src/alpha2_relay.rs`): the agent moves to the relay in memory
  only (`Settings::t3native_normalize`, `Kept`: the file keeps alpha.2's values), Pi's conversation is carried into
  the journal with the switchover's salvage, nothing alpha.2 wrote changes, and Setup opens on Connect T3 Code alone
  (`UiUpdate::ShowSetupUpdate`), once. Setup never waits on T3 Code there: missing, closed, unpaired or without an
  agent account, the page says what to do and its button goes on without an agent; Getting ready's agent row is
  optional. Listening, the archive and islands keep working.
- The coding agents' configs are written only after the user's Write or Set Up (`harness_autonomy::entries_allowed`).
  Setup has no Arsenal step: it registered Arsenal with the built-in agent only.
- Check: `scripts/check.sh`'s `public-relay-edition` step (the public gates plus `public_t3`, `alpha2` and
  `relay_only` tests, with `--features app/public,app/relay-only`).

## Heimdall, the `t3` edition (`t3native` feature)

The t3 edition is the owner's daily Heimdall. It was built as "Heimdall T3" beside the personal Heimdall and renamed to
plain Heimdall on 4 Dec, when the personal app was retired (below). It keeps the personal edition's voice, models and
data rules, and drops the built-in agent: its agent is always the T3 Code relay thread, driven through Heimdall's MCP.

- Build: `scripts/bundle.sh --edition t3` gives `dist/t3/Heimdall.app`; `--edition t3 --test-fixture` gives an
  ad-hoc signed lab copy with no models in `dist/t3-fixture/`. Tests: `cargo nextest run -p app --features app/t3native`.
- Identity (all separate from the personal edition's): app ID `dev.heimdall.t3app`, name "Heimdall", bundle
  `Heimdall.app`, data folder `~/Library/Application Support/Heimdall Data` until a home is picked (pointer in
  `~/Library/Application Support/dev.heimdall.t3app/`), Keychain names starting "Heimdall T3 " (internal names, kept so
  the stored secrets stay found), T3 pairing `dev.heimdall.t3app.t3` (shown in T3 as "Heimdall connection"), friends
  identity of its own, Vella socket in its pointer folder, and MCP server `heimdall_t3` (tools `mcp__heimdall_t3__*`),
  so its entry never overwrites the `heimdall` entry the personal app wrote. A binary outside any bundle resolves as
  the t3 edition (`heimdall_home::FALLBACK_ID`). The app ID did not change with the name: macOS keeps permissions
  (TCC) and Keychain access by app ID and signature, so the renamed app keeps them.
- The rename of 4 Dec (`crates/home/src/rename.rs`, `scripts/rename_t3_data.sh`, `lab/rename-1204/runbook.md`): the
  name "Heimdall" and the folder `Application Support/Heimdall` already belonged to the personal edition (its data
  folder, now holding only Arsenal's legacy links), so the t3 data folder became `Heimdall Data`, never `Heimdall`. At
  its first start the renamed app renames `Heimdall T3` to `Heimdall Data` in place (one rename on one volume: the same
  files and inodes, the archive untouched), leaves a link at `Heimdall T3`, points the pointer at the new name (the old
  pointer kept as `home.json.before-rename`) and writes `rename-from-t3.json`. It never merges into a `Heimdall Data`
  that exists: it then stays on `Heimdall T3` and logs why. A crash at any step is finished at the next start.
  `scripts/rename_t3_data.sh --status | --dry-run | --rollback` reads, predicts and undoes it byte for byte. The build
  before the rename still runs on the renamed folder (it reads the pointer and the link).
- The personal app retired: the rename install moves `~/Applications/Heimdall.app` (app ID `dev.heimdall.app`) to
  `dist/rollback/personal-heimdall-retired`, kept, never deleted, so nothing can open it against the t3 data and two
  apps never share the name. Its data folder, preferences and Keychain items are left as they are. The checks that
  tell the two apps apart read the app ID first and never take this app's own bundle for the other (`daily.rs`
  `other_running`, `listener_guard.rs`, `bundle.sh`, the watchdog, the nightly steps); the personal app is shown as
  "Old Heimdall".
- Gone (compiled in, never reached; the other editions are unchanged): the Pi runtime and its process, session,
  compaction and supervision (the agent thread opens `Adapter::Relay`, `bridge/adapters.rs`), the bundled Node and Pi,
  the Splash engine and `inference-engine.json`, the Pi failure detector and the hand-back to Pi, the local-engine offer,
  the engine/provider keys of the `settings` tool (`settings_tool::T3_NOT_HERE`). `Settings::t3native_normalize`
  keeps relay mode on and background jobs on T3 instances whatever a file says.
- Stays: the relay controller, its grant and scoped server, `heimdall-emergency mcp`, account recovery between T3
  accounts, the Agent switch (off: Heimdall keeps listening and recording and sends the relay nothing).
- The record: the readers of Pi's session (plan refresher, Goals, chat history, a takeover's context) read
  `crate::record::ConversationRecord` instead. The store lane's `heimdall-journal` implements it; until it is
  installed (`record::install`) the stub keeps nothing and reads empty.
- One listener: while the personal or public Heimdall uses a microphone (Core Audio's process objects,
  `capture::processes_using_input`), the t3 edition opens no capture and says "Old Heimdall is listening, so Heimdall
  stays quiet"; it starts when the other stops and stops when the other starts (`listener_guard.rs`). Only the t3
  edition yields.
- The daily Heimdall (`t3native_daily.rs`, parity gaps 1-2 of 21 Nov): while the personal or public Heimdall runs (its
  main process, read from `ps`), it owns the phone and the deny-list hook and the t3 edition leaves both alone,
  looking again every 30 s. Once no other Heimdall runs, the t3 edition starts the phone (endpoint, the HeimdallPhone bridge on
  its shared folder, so the phone keeps its pairing; the bridge's `flock` keeps one bridge) and its harness pass points
  the hook at its own CLI and data folder, backed up first, with the hook from before kept in
  `<data>/harness-backups/hook-before-t3.json`. Opening the personal Heimdall again takes both back (its own start
  pass rewrites the hook; its bridge waits for the lock).
- Harnesses: Setup's Connect T3 Code step lists the coding agents T3 Code finds on the Mac, found the way T3 Code
  finds them (`setup_wizard::t3_harnesses`), and Connect writes the `heimdall_t3` entry into each of them
  (`harness::ensure_mcp`); a row's Write retries one and shows the by-hand line (`harness::mcp_by_hand`); each start repairs the entries that
  exist and, once Setup is finished (settings copied from the personal Heimdall), writes the missing one for Claude
  Code and the relay's harness (`harness_autonomy::t3_add`).
- Install gate: the t3 edition's stage is `~/Applications/.Heimdall.app.stage`, its process "Heimdall" (until the
  rename install, `.Heimdall T3.app.stage` and "Heimdall T3", which the build before checks); its Quit
  click passes only with its own stage and the GO INSTALL grant, and kills aimed at it are refused like the
  installed app's (`deny.rs`). The install watchdog takes `WATCHDOG_EDITION=t3` (rollback `dist/rollback/previous-t3`; the rename
  install adds `WATCHDOG_RENAME=1`, which puts the build before back at `Heimdall T3.app`).
- The Custom provider (an OpenAI-compatible URL and key) goes to OpenCode in T3 Code, whose models then serve the relay
  and the background jobs ([custom-provider.md](custom-provider.md)).
- Switching over (history, 20 Nov): `scripts/switchover_to_t3.sh` copied the personal Heimdall's data into the t3
  folder (`lab/t3native/switchover.md`); it names the folders as they were then.

## See also

- [install.md](install.md): building, installing and rolling back a build
- [updates.md](updates.md): the public edition's updater and releases
- [models.md](models.md): first-run downloads and model settings
- [home.md](home.md): the home folder, the data folder and the pointer
