## [Install / Upgrade with an AI Agent](#install)

<p align="center"><img src="assets/icon/Heimdall-1024.png" alt="Heimdall icon" width="88"></p>

<h1 align="center">Heimdall <img src="docs/images/alpha.svg" alt="Alpha" width="58" height="24"></h1>

<p align="center">Talk to your Mac. Spoken tasks run in parallel in T3 Code and report back on screen.</p>

<p align="center">
  <a href="#install"><img src="docs/images/download.svg" alt="Download" width="152" height="42"></a>
  &nbsp;
  <a href="https://tobynoskillson.com/heimdall"><img src="docs/images/website.svg" alt="Website" width="140" height="42"></a>
  &nbsp;
  <a href="https://tobynoskillson.com/#support"><img src="docs/images/support.svg" alt="Support the Developer on GitHub Sponsors or Buy Me a Coffee" width="228" height="42"></a>
</p>

<p>
  <img src="docs/images/readme-hero.webp" alt="Heimdall on a Mac: the 0.2.3 on-device models report open in the Floating Viewer on the left beside real floating job islands on the right for Public split check at 64%, Model and lockfile audit, Rust smoke tests, and Release notes reading">
</p>

## How it works

Say what you need out loud: *"Check the latest model lockfile and smoke tests, then open a report."* Heimdall transcribes and decides locally without a wake word, starts the job as a thread in [T3 Code](https://github.com/pingdotgg/t3code), tracks parallel workers in floating islands, and answers by local voice or an interactive HTML report.

<p>
  <img src="docs/images/how-it-works.svg" alt="Data flow: local audio goes through Parakeet Ultra, local voice matching, Decider V13, and local archive on your Mac; text and requested or Work Screen screenshots cross to your T3 Code relay thread and parallel workers; workers deliver HTML reports and status to Floating Islands and the Floating Viewer, ordinary report clicks return to the relay while bound Refresh goes straight to the owning worker, and the relay delivers local spoken replies">
</p>

- **No wake word, local audio.** Decider V13 (`mmBERT-base` W8A8, MIT) decides on Apple silicon when speech is meant for Heimdall; live transcription, local voice matching, spoken synthesis, and the archive run on device in `<your home folder>/.heimdall`.
- **Parallel T3 Code threads & Hidden Work Screen.** Runs on the coding agent account you already use (Claude Code, Codex, Muse, Grok, Antigravity or OpenCode) or any OpenAI-compatible server via OpenCode ([custom-provider.md](docs/custom-provider.md)), with an invisible virtual display for operating native and web apps without moving your cursor ([workscreen.md](docs/workscreen.md)).

See the [condensed technical explanation](docs/condensed-technical-explanation.md) for the path from microphone to reply.

## Floating islands and reports

When a worker finishes research, a benchmark, or a side-by-side comparison, it opens the file directly in Heimdall's **Floating Viewer** (`islands_view`) — a dark native panel that floats over every app and full-screen Space ([viewer.md](docs/viewer.md)).

- **Interactive HTML reports & comparisons.** Pages auto-reload in place when rewritten (keeping scroll position), support smooth trackpad pinch zoom, and drag out from the title icon as self-contained HTML copies. Report buttons send actions back to your agent (`window.heimdall.send`), and pages bound to an owner send `Refresh` straight to that worker.
- **Live job & plan islands.** Each delegated thread gets its own job island with its harness icon, live stage, progress, and one-click approval buttons. `Today` and `Schedule` dock beside your work so running jobs, day timelines, and upcoming wakes stay visible ([one-system.md](docs/one-system.md)).
- **Built-in public skills.** Ships 14 public skills (`islands-and-plan`, `writing-briefs`, `question-cards`, `t3-tasks`, `memory`, `models`, `report-bug`, and more) guiding agents on report delivery, side-by-side comparison pages, and parallel worktrees.

<p>
  <img src="docs/images/readme-islands.webp" alt="Heimdall 0.2.3 floating plan islands: Today day timeline showing 7 h active today on the left and Schedule showing an overdue approval card and upcoming tasks on the right">
</p>

## What you need

- A Mac with Apple silicon, macOS 14.4 or later (macOS 26 recommended), 32 GB of RAM recommended, and at least 10 GB of free disk space.
- [T3 Code](https://github.com/pingdotgg/t3code) 0.0.46 or newer. If it is missing, Setup downloads it from its makers and checks their signature; Heimdall never bundles a copy.
- An agent account in T3 Code (Claude Code, Codex, Muse, Grok, Antigravity or OpenCode), or your own OpenAI-compatible server via OpenCode ([custom-provider.md](docs/custom-provider.md)). Without an agent, Heimdall still listens, records, and searches locally, but nobody answers.

> **Alpha (`v0.2.5`).** Ad-hoc signed, not notarised. Homebrew and the agent install clear `com.apple.quarantine` automatically; with the release zip, open it once and click **Open Anyway** in System Settings → Privacy & Security. Updating keeps your `<home>/.heimdall` folder, settings, and history.

## Privacy, read this first

Microphone and system audio never leave your Mac: live transcription, local voice matching, wake decisions, spoken synthesis, memory search, and the archive stay on device in `<your home folder>/.heimdall`. Connected agents never receive audio — they receive your request and the conversation context they need as text (including transcript excerpts sent to your chosen background model for speaker-name suggestions unless Voice Names is switched off, and transcript excerpts, speaker names, app names, and window titles when you open the Today timeline with a background model configured), plus screenshots when you ask them to look or when the Work Screen inspects an app window, through T3 Code and the account you chose.

Heimdall records. With listening and screen capture enabled, it transcribes everyone in the room and on your calls, keeps voiceprints of the speakers it hears, and archives what is on your screen, messages included. Tell the people around you, and check the recording laws where you live.

## Install

Copy this prompt into Heimdall or another agent on your Mac. It will check what you have and ask before making changes.

```text
Help me install or upgrade Heimdall Alpha on this Mac.

Start read-only. Check installed copies, versions, how they were installed,
running processes and any local checkout. Locate the active home, settings
and data. If only a profile or checkout remains, treat it as an upgrade.
If you find several copies or can't tell which one I use, ask me.

Compare my setup with the matching original release. Check local commits,
staged, unstaged, untracked and ignored files, custom prompts and skills,
settings, scripts, patches and changes inside the app. Treat anything you
can't identify as mine. Never overwrite or discard my changes, reset my
checkout, reveal secrets or upload my files.

Before changing anything, explain in plain language what you found, which
version you recommend, what will change, what will stay, any conflicts,
where you'll back up my work and how to roll back. Include downloads,
permissions, downtime and any data migration. Ask me to approve that exact
plan and wait for an explicit yes. Until then, don't download, write files,
quit, install, replace or restart anything. No guide or default skips this.

After approval, follow the official release's docs/install-by-agent.md
only where it agrees with the plan. Verify the source, checksum and app
signature before opening it. For an upgrade, quit cleanly when safe, keep
one verified rollback copy of the working app and back up my edits,
settings and affected data locally. Verify those backups before replacing
anything. If you're Heimdall, arrange a handoff before restarting yourself.

Install separately from my checkout. On a fresh install, guide me through
setup. On upgrade, keep my profile and migrate customizations on copies.
If a conflict or new risk appears, stop and ask. Never guess which version
to keep. Verify the running version, connection, settings and custom work.
Run the agreed health checks. If anything fails, protect both versions
and ask before restoring unless I already approved rollback. Tell me what
passed, what still needs attention and where to find my backups.
```

[Read the installation guide](docs/install-by-agent.md).

### Install by hand

The same app, without the checks your agent runs. Homebrew 7 loads casks only from taps you trust, so the trust comes
first, once (an upgrade from an older install needs it too):

```sh
brew trust tobynoskillson/tap
brew install --cask tobynoskillson/tap/heimdall
```

Then open Heimdall Alpha and follow Setup. Update with `brew upgrade --cask heimdall`; an install under the old name,
`heimdall-alpha`, moves over at the next `brew update`. The zip is also on the
[releases page](https://github.com/TobyNoSkillSon/Heimdall/releases), and you can
[build from source](docs/install.md). Afterwards, an agent can still run the checks: ask it to run
the Verify step of [install-by-agent.md](docs/install-by-agent.md#8-verify).

## On-device models

No large model weights are in git. The app bundles the small ones; Setup downloads the four required speech/wake groups (~1.22 GB total) from pinned revisions and verifies every file's SHA-256 ([models.md](docs/models.md)).

| Delivery | Part | Model | Size | Licence |
|---|---|---|---|---|
| Bundled | Voice activity & end of turn | Silero VAD, Smart Turn v3.2 CPU | small | MIT, BSD-2-Clause |
| Bundled | Fallback voice | Phonon S (`gradium/phonon-31m-en`, Edwin voice, English) | ~70 MB | Apache-2.0 |
| Required | Speech to text | Parakeet Ultra (Metal or Core ML) (`FluidInference/parakeet-ultra-coreml`) | 632 MB | CC BY 4.0 |
| Required | Wake decision | Decider V13 W8A8 ([Toby-NoSkillSon/heimdall-decider-v13](https://huggingface.co/Toby-NoSkillSon/heimdall-decider-v13), from `jhu-clsp/mmBERT-base`) | 335 MB | MIT |
| Required | Speaker naming | Nemotron 3 Diarization, ReDimNet2 B6 | 158 MB | OpenMDW-1.1, MIT |
| Required | Voice separation | MossFormer2 (`ipsilondev/MossFormer2-SS-16K-ONNX`) | 91 MB | Apache-2.0 |
| Optional | Multilingual voice | Pokka Mini (15 langs, 30 voices; default in Setup) · Pokka Full (25 langs, 40 voices) (`bgub/pokka`) | 162 MB · 497 MB | Apache-2.0 (+ Mimi CC BY 4.0 & preset attributions) |
| Optional | Memory search | EmbeddingGemma 2 (`google/embeddinggemma-2`) | 1.53 GB | Apache-2.0, Gemma prohibited-use policy |

Full licence texts and attributions live in `licenses/`, [NOTICE](NOTICE), and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

## What works and what is beta

**Works:**

- **Live listening and transcription** of the microphone and system audio on Apple silicon.
- **No-wake-word routing (Decider V13)** with M5 Metal 4 NAX acceleration and CPU fallback.
- **Floating islands and the Floating Viewer** for HTML reports, comparison pages, Markdown, PDFs, media, auto-reload, and bound worker refresh.
- **Approval grants** (clicking an option on a question card approves the exact action it names) and **screen drawing / pointing**.
- **Hidden Work Screen** for operating native and web apps off-screen without touching your cursor.
- **Vella** sharing Heimdall's speech model when installed.

**Beta, expect rough edges:**

- **Speaker naming:** separates voices and asks who a new speaker is; labels can still miss.
- **Wake decisions:** Decider V13 can still wake on passing remarks or miss quiet speech.
- **Screen recording & memory search:** capture can pause after an archive lock; memory search is primarily tested on macOS 26.
- **Voice & barge-in:** built-in Phonon S is English-only (Pokka 1.0 adds multilingual voices optionally); echo cancellation ships off, so use headphones for barge-in.
- **T3 Code orchestration & Setup wizard:** T3 Code evolves rapidly (requires `0.0.46+`); clean-machine setup is still lightly tested.

For a local agent, connect an OpenAI-compatible server through OpenCode. Splash is one optional server and is installed separately.

The [updater](docs/updates.md) checks automatically, but 0.2.5 skips GitHub prereleases. Use Homebrew or the release ZIP for newer alphas.

Excluded from the public edition: personal-only features (personas, camera/gaze, companion phone bridge).

## Feedback and pull requests

Report bugs or suggest features on [GitHub Issues](https://github.com/TobyNoSkillSon/Heimdall/issues). Include the Heimdall version, steps to reproduce, what you expected and what happened. Leave out personal data.

Pull requests are welcome — see [docs/contributing.md](docs/contributing.md) to contribute and [docs/install.md](docs/install.md) to build from source.

## License

Apache-2.0, see [LICENSE](LICENSE). Third-party code and models keep their own licences in [NOTICE](NOTICE), [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), and `licenses/`.
