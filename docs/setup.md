# Set up Heimdall

How a new user gets from a fresh install to a first spoken answer: installing the app, every step of the Setup window,
what each step downloads or changes, what only the user can click, and `Heimdall setup`, the command a coding agent
(Claude Code, Codex, OpenCode) runs to do the same end to end. The window and the command share one set of actions and
one set of checks.

Read this when: you install Heimdall for the first time, you help a user through Setup, an agent must set Heimdall up
from a terminal, a Getting ready row stays red, agents' commands run slowly, or you change a Setup step.
Code: `crates/ui/src/mac/setup/` (the window), `crates/app/src/setup_wizard.rs` (its actions in the app),
`crates/app/src/pipeline/setup_ready.rs` (Getting ready's checks), `crates/app/src/pipeline/setup_phrase.rs` (the
spoken last step), `crates/app/src/setup_cli.rs` (the command).

This page describes the public edition, Heimdall Alpha, from 0.2: its agent runs in T3 Code (`relay-only`,
[editions.md](editions.md), "The parts of t3native"). The personal edition's Setup has fewer steps. Updating from
0.1.0-alpha.2: [Updating from alpha.2](#updating-from-alpha2).

## Before you start

- A Mac with Apple silicon on macOS 14.4 or later (`LSMinimumSystemVersion` in `scripts/bundle.sh`).
- About 5 GB of free disk and a network connection for the first-run models (below).
- A microphone. Setup does not finish without one.
- T3 Code (Setup installs it from its makers when it is missing) and an agent account signed in there: Claude Code,
  Codex, Grok or Antigravity. Without one, Heimdall listens, records and shows islands, and
  nobody answers.

## Install and first run

1. Get the app. Either install the Homebrew cask (`brew trust tobynoskillson/tap && brew install --cask tobynoskillson/tap/heimdall`; the cask is
   `packaging/homebrew/heimdall.rb`; an install under its old name `heimdall-alpha` moves to `heimdall` at the next
   `brew update`, and `brew upgrade --cask heimdall` upgrades it from then on), or download
   `Heimdall-Alpha-<version>-arm64.zip` from the repository's GitHub releases, unzip it and move `Heimdall Alpha.app`
   to `/Applications`. To build it from source instead (Xcode with its Metal Toolchain, Rust, CMake and Python 3.11+),
   follow [install.md](install.md#before-the-first-build), then continue at step 3; a local build carries no
   download flag.
2. The app is signed but not notarised. The cask clears the download flag itself; after a manual download, clear
   it before the first launch:

   ```sh
   xattr -dr com.apple.quarantine "/Applications/Heimdall Alpha.app"
   ```

3. Open Heimdall Alpha. Setup opens in front, with its own menu bar (Heimdall ▸ Quit, Edit) while it shows.
4. Go through the steps (next section) with Continue, or click **Let my agent set it up** on Welcome and paste the line
   it shows into a coding agent ([`Heimdall setup`](#heimdall-setup-setup-from-a-coding-agent)).
5. Wait on Getting ready until every required row is green.
6. Say "Heimdall, show me what you can do" (with the assistant's name if you changed it). Setup closes.
7. Check it worked: the agent answers out loud with a short demo, and Heimdall's mark stays in the menu bar. Heimdall
   lives in the menu bar only from then on.

```mermaid
flowchart LR
  A[Welcome] --> B[Name] --> C[Connect T3 Code] --> D[Listening] --> E[Voice] --> F[Allow]
  F --> G[Microphone] --> H[Home folder] --> J[Coding agents]
  J --> K[Vella] --> M[Customise] --> N[Getting ready] --> O["Say the phrase"]
```

## The steps

| # | Title | What it asks | What it does |
|---|---|---|---|
| 1 | Welcome to Heimdall | Set Up, or **Let my agent set it up** | The second shows the one line to paste into a coding agent, with Copy |
| 2 | What should I call you? | The user's name (optional) | Saved as the user's name; the greeting uses it |
| 3 | Connect T3 Code | Install (when missing), Connect, Write for a coding agent | T3 Code runs Heimdall's agent; Connect is the user's consent ([Connect T3 Code](#connect-t3-code)) |
| 4 | How should I listen? | Decider V13 | Continue selects the precision without downloading models |
| 5 | How should I sound? | One of Phonon S's 25 voices (Edwin by default) | Continue starts the model downloads ([What downloads](#what-downloads)). A voice picked here is kept over a mark's voice ([voices.md](voices.md)) |
| 6 | Allow Heimdall | Allow All | macOS asks for the Microphone (required) and System Audio Recording (optional); Screen Recording and Accessibility (optional) need the user in System Settings |
| 7 | Can you hear me? | The microphone (default: macOS's default input) | [The microphone](#the-microphone) |
| 8 | Where should I keep my files? | The home folder (default: the user's home folder) | Heimdall's own files go in `<home>/.heimdall` ([home.md](home.md)) |
| 9 | Let coding agents work without asking? | Set Up, Leave as Is | [harness-autonomy.md](harness-autonomy.md) |
| 10 | Do you want dictation with Vella? | Add Vella, Not now | Trusts the tap, then installs the Homebrew cask `tobynoskillson/tap/vella`; without Homebrew, opens Vella's page ([vella.md](vella.md)) |
| 11 | Customise me | A mark; the name, which is also the wake word | Each mark brings its own name and voice; a typed name or a voice picked in step 5 is kept ([personalise.md](personalise.md)) |
| 12 | Getting ready | Nothing to click | A checklist; once all green, the user says the phrase ([Getting ready](#getting-ready)) |

- The microphone is the only required permission. Listening runs on the microphone alone; app audio joins when System
  Audio Recording is allowed, at any later time, without restarting the microphone ([capture.md](capture.md)).
  Heimdall sees the screen and acts in apps only with Screen Recording and Accessibility. No optional permission holds
  Setup back.
- When the macOS prompts close, Setup takes focus back, so its menu bar shows and Return keeps working.

## Connect T3 Code

Heimdall's agent is a thread in T3 Code. Heimdall has no agent, provider keys or local engine of its own.

1. **T3 Code**: found in `/Applications` or `~/Applications` (0.0.46 or newer, checked), or Install: Heimdall downloads
   T3 Code's official release into `~/Applications` and checks its size, SHA-512 and T3 Tools' signing team
   (`crates/t3/src/install.rs`). Heimdall never ships a copy of it. Open T3 Code once, then press Connect.
2. **Connect** is the user's consent. Heimdall pairs through T3 Code's own command (a 30-day token, shown in T3 Code's
   Settings → Connections, where it can be revoked).
3. **Heimdall's MCP entry**: Connect writes the `heimdall` server into each coding agent T3 Code finds (Claude Code,
   Codex, Grok, Antigravity, OpenCode), and into one found later while the page shows; Write adds a single one; the
   line under the list adds it by hand. Connect, Write or Coding Agents ▸ Set Up in this version also lets Heimdall
   keep the entry of the agent the relay runs on; without one of them (a Connect carried from alpha.2 does not count),
   it touches no coding agent's file.

When no T3 project contains Heimdall's home folder, Heimdall makes one for its agent (`emergency::relay_root`): at the
home folder, or, when that is the user's whole home, at `<data>/agent/t3-workspace`. T3 Code reads a project's
folders, so a project over the whole home made macOS ask to let T3 Code into Documents.

Setup never waits here. With T3 Code missing, closed, not answering or without an agent account, the page says what
to do, with Open T3 Code where it helps, and the button reads **Continue Without Agent**. Listening, the archive,
memory search and islands keep working meanwhile; Getting ready's Agent row is grey and does not hold Setup back. Which model and account the agent uses: Agent ▸ Agent and Model, from what T3 Code offers.

## What downloads

Continue on step 4 starts the downloads (`model_store::first_run_groups`). They come from the official Hugging Face
repositories at pinned revisions (`crates/app/src/model_downloads.lock.json`), go into `<home>/.heimdall/models`, and
each file is checked against its SHA-256. Three models download at once, Parakeet, the speakers and the decider first (what
listening waits for); each resumes after a dropped connection and retries by itself after a failure, and a failed one
never holds up the rest.

Parakeet, the speaker models, the decider, MossFormer2 (1.22 GB total, excluding optional EmbeddingGemma 2). Each model, its size and its pin:
[models.md](models.md#first-run-downloads-public-edition).

## The microphone

- The card shows the input Heimdall listens to (macOS's default input until the user picks another), a level meter,
  and a pop-up of every connected input.
- A pick is the menu's own microphone choice, saved ([settings.md](settings.md)).
- The meter opens the input only while this step is on screen and the microphone is allowed. It records nothing.
- With no input connected the card says "No microphone found"; Getting ready's Microphone row is then red until one
  is plugged in or chosen.
- Listening is on by default. It starts as soon as its models are in and keeps running after Setup.

## Getting ready

One row each. The phrase card appears only when every model download has finished and every row is green; an
optional row never holds it back. A red row says why and offers its fix. Once every model is in, their rows become one
"Models" row with their total size, so the card fits under the list at the window's default size; when the card
arrives or moves (more rows above it), the page scrolls it into view (VM run 14 Nov: ten rows pushed it under the
fold).

| Row | Green when | Otherwise |
|---|---|---|
| Parakeet, Speakers, MossFormer2, Memory ranking (the reranker; never its model's name) | downloaded and its SHA-256 matched | progress; Retry after a failure |
| Microphone | sound arrived from the chosen input in the last 5 s | "Waits for listening", "Opening the microphone…", "Listening for sound…"; red after `MIC_SILENT` (10 s) of silence: "No sound from …" or "No microphone found" with Choose… (back to step 7); "Couldn't start listening: …" with Retry; "Microphone access is off in System Settings" with Allow… while macOS denies it (`setup_ready::microphone_access`) |
| Voice | Phonon S loaded with the chosen voice and Heimdall's own voice learnt from it | "Speaking is off" with Turn On; "Couldn't learn the voice yet" with Retry |
| Listening | Parakeet loaded, listening running and the Microphone row green | "Waits for the microphone", "Waits for its models"; "Allow Heimdall first" with Allow…; "Listening is off" with Turn On |
| Decider | downloaded, its SHA-256 matched, loaded and answering | its download progress, Retry after a failed download; a failed load retries by itself |
| Archive search | Keyword search only | optional [meaning search](models.md#optional-archive-search) |
| Memory search (once EmbeddingGemma 2 is in) | its worker loaded and indexed | optional, in grey: "Needs 6 GB free memory" (`MEMORY_NEEDED`, the worker's `admissionBytes`) or "Starts with the first thing to index" |
| System audio (only while its ask is out, failed or denied) | never required | optional, in grey: "Waits for its permission", or "Off: not allowed" with Allow…; no row once its taps run |
| Agent | its T3 Code thread acts, and its pairing reads from the Keychain | "Starting its thread in T3 Code…"; "T3 Code isn't connected yet" with Connect…; "No agent signed in to T3 Code" with Sign In…, always in grey and optional until ready (`setup_ready::public_t3_agent_row`) |

## Say the phrase to finish

Getting ready cannot be clicked through. Once every row is green, a card shows the phrase "Heimdall, show me what you
can do" (with the assistant's name; always English) and five level bars that move only while sound comes in. The user
says it, and Setup closes when Heimdall hears it.

- The match ignores case and punctuation and accepts it with or without a wake name in front, since speech
  recognition may hear "Heimdall" as "Hindor" or "Hindol" (`setup_phrase::heard`). Close variants count ("could",
  "show us").
- The words become the agent's first message (`setup_wizard::SAID` and `DEMO`): the agent answers with a short spoken
  demo, not a tour (the public `onboarding` skill's "First run").
- The audio becomes the user's voice profile (`user-voice.json` in the data folder, `UserVoice::enrol`). Until a
  profile has the user's voice, only the wake name wakes the agent, so background talk cannot
  ([decision-chain.md](decision-chain.md), [speakers.md](speakers.md)).
- After `HINT_AFTER` (8 s) of silence the card shows "Say it a little louder" and keeps listening.
- Only when the microphone has truly failed (no input, a capture that did not start) does the card show why, its fix,
  and **Start without speaking**. That ends Setup with a plain greeting instead (`setup_wizard::GREETING`).

## Updating from alpha.2

`brew upgrade --cask heimdall-alpha` (or the newer zip) replaces the app; the folder, settings and archive stay.

- **The agent** moves to T3 Code. The settings file keeps alpha.2's own choice, so alpha.2 reads it if it is put back.
- **The conversation** with alpha.2's built-in agent is carried into the new conversation record (`<data>/journal`) at
  the first launch, once; its own files are left as they were (`crates/app/src/alpha2_relay.rs`,
  `<data>/migrations/alpha2-relay.json` says what was carried).
- **Setup opens once, on Connect T3 Code alone**; Done or Not Now closes it for good (closing the window shows it
  again at the next launch). The menu's Set Up… opens it later. Everything else Setup did stays as it was.
- **Permissions**: the app is ad-hoc signed, so macOS asks for the microphone, system audio and screen again, and
  saved keys read as unreadable. If T3 Code was connected before, Connect asks for the click again. The old
  provider keys are not used any more; they stay in the Keychain.
- **Back to alpha.2**: quit Heimdall, install the alpha.2 zip over it and open it. It continues its own conversation;
  what was said since the update stays in `<data>/journal`, which alpha.2 does not read. Updating again later
  carries only what alpha.2 added. Settings added since are dropped at alpha.2's next save, and input that was still
  waiting for alpha.2's agent when it was replaced may reach it then.

## What only the user can do

macOS lets no program grant these. Setup and the command open the right place and wait.

| What | Where |
|---|---|
| Microphone (required) | Click Allow in the macOS prompt (after Allow All, or `--open-permissions`); plug one in if there is none |
| Screen Recording (optional) | System Settings ▸ Privacy & Security ▸ Screen Recording: turn on Heimdall Alpha |
| Accessibility (optional) | System Settings ▸ Privacy & Security ▸ Accessibility: turn on Heimdall Alpha |
| System Audio Recording (optional) | Click Allow in the prompt after Allow All; unanswered or denied, Getting ready's System audio row offers Allow… |
| An agent account | Sign in to one in T3 Code (Claude Code, Codex, Grok or Antigravity); for Claude Code, run `claude` in a terminal once |
| T3 Code's Connect | The Connect click, or `--t3 connect` given to the user's own agent |
| The phrase | Say it on Getting ready |
| Developer Tools (optional, faster agents) | System Settings ▸ Privacy & Security ▸ Developer Tools: turn on T3 Code and Heimdall Alpha ([below](#faster-agent-commands-developer-tools)) |

## Faster agent commands: Developer Tools

macOS checks a freshly built binary or a newly written script the first time it runs: `syspolicyd` runs a
Gatekeeper and XProtect assessment before it starts. An app listed and switched on
in **System Settings ▸ Privacy & Security ▸ Developer Tools** ("run software locally that does not meet the system's
security policy") is exempt, and so is every process it starts, down the whole tree: T3 Code → Claude Code or Codex
→ shell → build → test binary. Coding agents build and write new programs all day, so the check lands on their tool
calls.

Measured on an M5 Max, macOS 27.0.1, 14 Nov 2026, 10 to 20 runs each: a freshly built binary's first run took a median
300 to 720 ms outside the exemption and 4 to 6 ms inside it; a newly written script 370 ms against 9 ms. Commands that
run an existing program (`ls`, `git`, `zsh -c …`) cost the same 3 to 5 ms either way. On the same Mac, one morning of
agent work ran 322 of these checks in two and a half hours, a median 240 ms each, the slowest 18 s.

- **The trade-off.** Malware an agent downloads, builds or writes and then runs from an exempt app is not checked by
  XProtect at launch. It grants no file, screen or network access, and Eclectic Light's tests on macOS 26 found that
  quarantined downloads are still blocked (not checked here). It is optional: everything works without it, only slower.
- **Which apps.** T3 Code, which starts every coding task, and Heimdall Alpha, whose agent runs shells and scripts. A
  terminal the user codes in can go on too. A process started outside the app's tree (a `tmux` server, a launch
  agent) needs its own entry.
- **Updates keep it.** The entry follows the app's bundle ID and signing identity: an update signed by the same
  developer keeps it (T3 Code's builds, and Heimdall Alpha's, which `scripts/bundle.sh` signs with one fixed
  identity). An ad-hoc signed app loses it on every update, as nextest's macOS guide reports for Homebrew's `tmux`.
- **Relaunch after switching it on.** `syspolicyd` asks once per running app and remembers the answer, so the
  exemption reaches an app's processes after that app is quit and reopened.

### How the agent sets it up

1. Open the pane for the user; they never have to look for it:

   ```sh
   open "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_DevTools"
   ```

   Checked on macOS 27. If that opens Privacy & Security without the Developer Tools row, the pane is hidden on that
   Mac: `sudo spctl developer-mode enable-terminal` adds it (and Terminal), which needs the user's password, so the
   user runs it or approves it.
2. Tell the user, in one sentence: turn on T3 Code and Heimdall Alpha, using **+** to add one that is not listed, then
   quit and reopen each.
3. Check from the app's own tree. A T3 task's result covers T3 Code, the agent's own covers Heimdall Alpha; in each, time a script that has never
   run:

   ```sh
   d=$(mktemp -d); printf '#!/bin/sh\n# %s\n' "$$-$RANDOM" > "$d/c.sh"; chmod +x "$d/c.sh"; /usr/bin/time -p "$d/c.sh"
   ```

   `real` under `0.05` means exempt; `0.15` or more means the check still runs: the app is off in the list or was not
   reopened. Run it twice if the first answer is in between.

## `Heimdall setup`: setup from a coding agent

The command is the app binary itself: `"/Applications/Heimdall Alpha.app/Contents/MacOS/Heimdall" setup …` (called
`heimdall` below). Heimdall must be running: the command writes the choices into a request the running app applies
through the Setup window's own actions, and reads back Getting ready's rows. It never prints or stores a secret: a key
comes from an environment variable named by a flag.

What **Let my agent set it up** gives the user to paste (`setup::agent_line`, with the running app's path):

```text
Set up Heimdall for me. Run "/Applications/Heimdall Alpha.app/Contents/MacOS/Heimdall" setup --help and follow it.
```

### Commands

| Command | Does |
|---|---|
| `heimdall setup --help` | A short guide for agents: the commands, the user's clicks |
| `heimdall setup --plan [flags] [--json]` | What would happen (the agent, downloads and sizes, the user's clicks); changes nothing |
| `heimdall setup --defaults [flags] [--json]` | Applies the defaults (below); any flag given takes precedence |
| `heimdall setup [flags] [--json]` | Applies only the flags given |
| `heimdall setup --check [--json]` | Getting ready's rows now |
| `heimdall setup --wait [--timeout SECONDS] [--json]` | `--check` every 5 s until all green, a row needs the user, the agent fails, or the timeout (default 1800) |
| `heimdall setup --finish [--timeout SECONDS]` | Once every row but the phrase is green, waits for the user to say the phrase |
| `heimdall setup --list-microphones [--json]` | Every connected input, one per line (`--json`: an object with `uid`, `name`, `default`); the `uid` and `name` go into settings.json's `microphone` |
| `heimdall setup --verify [--ask] [--json]` | The installing agent's checklist, one `PASS`, `FAIL` or `SKIP` line per item with a `fix:` line under each failure; exit 0 when every required item passes, 1 otherwise. `--ask` sends the agent one typed test turn and waits up to 120 s for its spoken reply ([below](#installed-by-an-agent-with-no-setup-window)) |
| `heimdall setup --wizard` | Opens the Setup window |

### Flags

| Flag | Values | Step |
|---|---|---|
| `--provider` | `t3` (the agent runs in T3 Code; `claude-code` means the same), `custom` (an OpenAI-compatible endpoint through OpenCode in T3 Code; needs `--custom-url`) | 3 |
| `--custom-url URL` | the endpoint's base URL: `https://`, or `http://` only for `localhost` and `127.0.0.1` ([custom-provider.md](custom-provider.md)) | 3 |
| `--custom-key-env VAR` | the name of the environment variable that holds the endpoint's key (never the key itself); left out for an endpoint without a key | 3 |
| `--decider-precision` | `4` (default), `8`, `16` | 4 |
| `--voice NAME` | one of Phonon S's voices | 5 |
| `--open-permissions` | | 6: Allow All; the macOS prompts appear for the user |
| `--home PATH` | an existing folder (default: keep the current one); applied last, as the move relaunches Heimdall | 8 |
| `--t3` | `connect` (default with `--provider` or `--defaults`), `skip` | 3 |
| `--harnesses` | `set`, `leave` (default) | 9 |
| `--vella` | `add`, `skip` (default) | 10 |
| `--user-name TEXT` | the user's name | 2 |
| `--mark NAME` | `helmet`, `sparkle`, `leaf`, `moon.stars`, `bird`, `cat`, `hare`, `flame`, `bolt`, `crown`, `eye`, `atom` (`setup_cli::MARKS`); brings its name and voice unless `--name` or `--voice` is given | 11 |
| `--name TEXT` | the assistant's name and wake word (default Heimdall) | 11 |
| `--json` | | one JSON object per line |

### Defaults

- Agent: `t3`, always: T3 Code installed if missing and connected. There is nothing to ask.
- Everything else is the window's suggestion: the V13 decider, Edwin, the name Heimdall, the current home folder,
  Vella skipped, the coding agents left as they are.

### Output and exit codes

`--json` prints one object per line: `{"step": "...", "state": "...", "detail": "..."}`. Applied choices read
`done`, `--plan` lines `planned`, and anything waiting on the user `needs_user`. Getting ready's rows come last as
`"step": "ready:<row>"` with `ready`, `working`, `needs_user`, `failed` or `optional`. Without `--json` the lines are
plain text.

| Code | Meaning |
|---|---|
| 0 | Every row green (`--check`, `--wait`), the user said the phrase (`--finish`), or the choices were handed to the app |
| 2 | Needs the user: a click, a sign-in in T3 Code, or the phrase; `detail` says which |
| 4 | The agent failed |
| 1 | Anything else: Heimdall not running, a bad flag, rows still working when `--check` or the timeout ran |

### An agent's run

1. Show the plan:

   ```sh
   heimdall setup --plan --defaults --json
   ```

2. Apply it and open the permission prompts. Exit 2 lists what the user must click; tell them, one sentence each.

   ```sh
   heimdall setup --defaults --open-permissions --json
   ```

3. Wait until green or until a row needs the user:

   ```sh
   heimdall setup --wait --json
   ```

4. When only the `phrase` row is left (exit 2), tell the user to say "Heimdall, show me what you can do", then wait for
   it:

   ```sh
   heimdall setup --finish
   ```

5. Check it worked: `--finish` exits 0 with "the user said it: Setup is finished and the agent answers".

Heimdall's MCP server has no setup tools; an agent uses the command ([mcp.md](mcp.md)).

### How it reaches the app

- The command writes one request file into `<data>/setup/requests/`. The running app takes it on its next settings
  tick (every 2 s) and applies each choice as the Setup window's matching action (`setup_cli::actions_for`).
- The app rewrites `<data>/setup/status.json` with Getting ready's rows every `HEARTBEAT` (10 s), and `--check` reads
  it. A status older than `STALE` (30 s) means Heimdall is not running, and the command exits 1.
- `--finish` is applied only if Getting ready is all green at that moment in the app, never on the status file's word.

`<data>` is Heimdall's data folder, normally `<home>/.heimdall` ([home.md](home.md)).

## Installed by an agent, with no Setup window

The default install ([install-by-agent.md](install-by-agent.md)): the user's coding agent asks Setup's questions in
chat, one at a time, writes the config files itself and starts the app. The Setup window never opens.

1. The agent installs the app and, before its first launch, writes the home pointer
   (`~/Library/Application Support/com.tobynoskillson.heimdall/home.json`, `{"home": "<absolute path>"}`) and
   `<home>/.heimdall/settings.json`, each to a temporary name and then moved over.
2. The settings file carries `"setup_by_agent": true` and only the keys Setup's choices set: `identity`,
   `speech_voice`, `microphone`, `decider_precision`, `t3_connect_allowed`, `relay_entries_allowed`,
   `harness_autonomy`, `agent_relay_model`, `agent_relay_account`, `background_model` and `allowed_accounts`
   ([settings.md](settings.md)). A key left out takes its default.
3. At launch, `setup_by_agent` makes Heimdall treat Setup as finished: no window, the model downloads start, macOS's
   microphone prompt appears, the internal flags Setup would have written are filled in, and the agent gets its first
   greeting once it runs. There is no phrase to say.
4. The agent then runs `heimdall setup --t3 connect --json` (T3 Code installed if missing, and connected), the
   custom endpoint (`--provider custom --custom-url …`) and Vella if the user chose them, and opens the panes for the
   optional permissions.
5. It checks the result with `heimdall setup --verify --ask`, and `heimdall-emergency harness check` when coding agents
   were set to work without asking.

`--verify` prints its items in this order:

| # | Item | Passes when |
|---|---|---|
| 1 | `running` | Heimdall is running and no Setup window is open |
| 2 | `microphone` | the permission is granted |
| 3 | `screen-recording` | granted (optional) |
| 4 | `accessibility` | granted (optional) |
| 5 | `t3` | T3 Code is connected and answering |
| 6 | `agent` | an agent account or custom model can run the main agent (it names which) |
| 7 | `turn` | with `--ask`, the test turn "Self-check from the installer: reply with one short sentence." was answered; SKIP without it |
| 8 | `custom` | the custom endpoint answers a tiny test request; SKIP when none is set |
| 9 | `decider` | downloaded and loaded (it names the model, such as Decider V13) |
| 10 | `voice` | Phonon S is loaded and the agent's reply was spoken |
| 11 | `background` | the last background job ran on the chosen background model, not a fallback; SKIP with no background model or no job yet |
| 12 | `models` | every first-run model is downloaded and its SHA-256 matched |

Each line reads `PASS|FAIL|SKIP <n> <key>: <detail>`, with a `fix:` line under a failure; `--json` prints one object
per line.

## After an update

macOS ties the microphone, Screen Recording and Accessibility grants, and access to the provider keys Heimdall saved in
the login Keychain, to the app's signature. An ad-hoc signed build (`scripts/bundle.sh --adhoc`, the alpha releases)
has a new signature every build, so an update can lose them. At every launch of the installed app after Setup's Allow
All (`crates/app/src/launch_permissions.rs`):

- Microphone not decided for this build (also after `tccutil reset Microphone`), while Listening is on: macOS's
  prompt appears; the user clicks Allow.
- Microphone denied, while Listening is on: a red pill "Microphone access lost". Clicking it opens System Settings ▸
  Privacy & Security ▸ Microphone; turn Heimdall Alpha on. The pill goes when the grant is back.
- Screen Recording (while Seeing is on) or Accessibility, once held by this app and gone now: the same pill for that
  pane, and Screen Recording is asked for again. Never held: nothing, since both are optional.
- A provider key or T3 pairing the earlier build saved and this one can't read: a red pill "Saved key unreadable ·
  <provider>" and, while Setup is open, the Agent row's Re-enter Key…. Unlocking the Keychain does not help; entering
  the key again in Providers saves it for this build. A locked Keychain says "Keychain locked" and asks to unlock it
  first ([crates/app/src/keychain_notice.rs](../crates/app/src/keychain_notice.rs)).

## When Setup is closed or stops

- Closing the window before Setup is finished asks "Quit Heimdall? Setup isn't finished." (Quit, Cancel). There is no
  half-set-up Heimdall.
- A relaunch for any reason reopens Setup at the step it was on (`setup_wizard::resume_step`). A relaunch past step 4
  starts any download that had not begun.
- Later, `heimdall setup --wizard` opens the window again. The menu's Home Folder… opens it at the home step, and the
  menu's status line offers Set Up… when a permission was taken away.

## See also

- [harness-autonomy.md](harness-autonomy.md): what step 10's Set Up changes in each coding agent
- [home.md](home.md): the home folder, the data folder and moving them
- [models.md](models.md): providers, model choice and first-run downloads
- [chatgpt.md](chatgpt.md): the Codex (ChatGPT) sign-in
- [claude-relay.md](claude-relay.md): the agent as a Claude Code thread through T3
- [install.md](install.md): building and installing from source
- [resilience.md](resilience.md): when something fails after Setup
