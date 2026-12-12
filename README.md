<p align="center">
  <img src="docs/images/icon.png" alt="" width="88">
</p>

<h1 align="center">Heimdall <img src="docs/images/alpha.svg" alt="Alpha" width="58" height="24"></h1>

<p align="center">Talk to your Mac. Every job you mention starts at once.</p>

<p align="center">
  <a href="#install"><img src="docs/images/download.svg" alt="Download" width="152" height="42"></a>
  &nbsp;
  <a href="https://tobynoskillson.com/heimdall"><img src="docs/images/website.svg" alt="Website" width="140" height="42"></a>
  &nbsp;
  <a href="https://tobynoskillson.com/#support"><img src="docs/images/support.svg" alt="Support the Developer on GitHub Sponsors or Buy Me a Coffee" width="228" height="42"></a>
</p>

<p>
  <img src="docs/images/readme-hero.webp" alt="Heimdall on a Mac: the Decider V6 report open from its job island, a Benchmark job at 62%, the Nightly build done and an Auth refactor job reading">
</p>

## Install

To install, ask your coding agent to do it.

> If you want to use my app, you must use my philosophy of offloading almost everything to the agent.

Paste this into Claude Code, Codex, OpenCode or any agent that runs commands on your Mac:

```text
Install Heimdall on this Mac. Follow
https://raw.githubusercontent.com/TobyNoSkillSon/Heimdall/main/docs/install-by-agent.md step by step,
like an interactive installer: one short question at a time, each step checked before the next, and its
Verify checklist at the end.
```

It asks a few short questions (your AI, the model, the voice, the permissions; Enter takes the default), downloads and
verifies Heimdall and the models (about 5 GB), installs T3 Code, starts Heimdall and tests it end to end: a live
answer with a tool call, your voice in and its voice out, on the AI you chose. You click the macOS permission prompts
and say one sentence. Add "just install it" to the prompt to skip the questions and take every default.
[What it runs](docs/install-by-agent.md).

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
[build from source](CONTRIBUTING.md#build-from-source). Afterwards, an agent can still run the checks: ask it to run
the Verify step of [install-by-agent.md](docs/install-by-agent.md#8-verify).

## What it does

Say it out loud: "Remember the test we were doing? Let's continue that." Heimdall starts the job at once as an agent
thread in [T3 Code](https://github.com/pingdotgg/t3code), gives it its own island on your screen, and answers out loud
when it is done.

- **No wake word.** It knows when you mean it. It asks only when it must.
- **Every job is a thread you can open.** Heimdall's agent and the helpers it starts run in T3 Code, on the agent
  account you already have there: Claude Code, Codex, Grok or Antigravity.
- **It remembers what was said.** "What was that library Maya mentioned on Tuesday?" finds the line in Tuesday's call
  and answers it.
- **Audio never leaves your Mac.** Speech to text, who is speaking, the wake decision, its voice and memory search all
  run on the Mac.

> **Alpha (v0.2.2).** An early build of the developer's own daily assistant. Expect rough edges and the beta features
> listed below. Updating from 0.1.0-alpha.2 keeps your folder, settings and conversation.

## What you need

- A Mac with Apple silicon and macOS 14.4 or later (macOS 26 recommended), 32 GB of RAM recommended.
- [T3 Code](https://github.com/pingdotgg/t3code) 0.0.46 or newer. If it is missing, Setup downloads it from its makers
  and checks their signature; Heimdall never ships a copy.
- An agent account in T3 Code: Claude Code, Codex, Grok or Antigravity. Without one, Heimdall still listens, records
  and searches, but nobody answers.
- Or your own model server: Agent and Model ▸ Custom Provider… takes any OpenAI-compatible endpoint and runs it
  through OpenCode in T3 Code ([custom-provider.md](docs/custom-provider.md)).

The app is ad-hoc signed, not notarised. Homebrew and the agent clear the download flag for you; with the zip, open it
once and click **Open Anyway** in System Settings → Privacy & Security. Update by giving your agent the same
prompt, or `brew upgrade --cask heimdall`; an install under the old cask name, `heimdall-alpha`, moves to `heimdall` at the next
`brew update`. To go back, install the older release's zip: your files stay as they were.

## Privacy, read this first

Audio never leaves your Mac. The microphone and recordings, speech to text, who is speaking, the wake decision, its
voice, memory search and the archive all stay on it, in `<your home folder>/.heimdall`. The agent you connect never
gets audio: it gets your request and the conversation it needs as text, and the screenshots it needs, through T3 Code
and the agent account you chose there.

Heimdall records. With listening and screen capture on, it transcribes everyone in the room and on your calls, keeps
voiceprints of the people it hears, and archives what is on your screen, messages included. Tell the people around
you, and check the recording laws where you live.

## Models

No model weights are in git. The app carries the small ones; Setup downloads the rest from their sources at pinned
revisions and checks each file's SHA-256.

| Part | Model | Size | Licence |
|---|---|---|---|
| Wake decision | Decider V8, 4-bit ([Toby-NoSkillSon/heimdall-d1-v8](https://huggingface.co/Toby-NoSkillSon/heimdall-d1-v8), fine-tuned from LiquidAI d1-2B) | 1.37 GB | LFM Open License 1.0 |
| Speech to text | Parakeet Ultra, Core ML (FluidInference/parakeet-ultra-coreml) | 0.6 GB | CC BY 4.0 |
| Memory search | EmbeddingGemma 2 (google/embeddinggemma-2) | 1.5 GB | Apache-2.0, Gemma prohibited-use policy |
| Memory search reranking | Qwen3-Reranker-0.6B (Qwen/Qwen3-Reranker-0.6B), downloaded at first run | 1.2 GB | Apache-2.0 |
| Speaker naming | Nemotron 3 Diarization, ReDimNet2 B6 | 0.15 GB | OpenMDW-1.1, MIT |
| Voice | Phonon S (gradium/phonon-31m-en) | 0.07 GB | Apache-2.0 |
| Voice activity, end of turn | Silero VAD, Smart Turn v3.2 | small | MIT, BSD-2-Clause |
| Voice separation | MossFormer2 (ipsilondev/MossFormer2-SS-16K-ONNX) | small | Apache-2.0 |

The Decider's licence allows commercial use only below USD 10 million in annual revenue. Full texts are in
`licenses/`; `NOTICE` and `THIRD_PARTY_NOTICES.md` list every bundled component.

## What works and what is beta

Works:

- **Listening and transcription** of the microphone and system audio, live.
- **Suggestions**: one card offered from the last ten minutes of conversation.
- **Drawing and pointing** on your screen, and drawing for it.
- **Fast reading** and the **MCP tools** the agent uses to act on the Mac.
- **Approval grants**: clicking an option on Heimdall's question card approves the one action it names.
- **Vella** sharing Heimdall's speech model, if you use it.

Beta, expect failures:

- **Speaker naming**: tells voices apart and asks who a new one is. Labels can be wrong.
- **Wake decision** (no wake word): it sometimes wakes when you were not talking to it, or misses you.
- **Screen recording and memory search**: capture can pause after an archive lock; memory search was tested on macOS 26 only.
- **Archive clips**: turns a past window of screen and audio into a movie. Lightly tested.
- **Voice**: English only, one small built-in voice, no instant acknowledgements.
- **Barge-in**: talking over Heimdall stops it. Echo cancellation ships off, so use headphones.
- **Floating cards and plan lists** (islands): the card agent sometimes needs a repair turn.
- **The agent in T3 Code**: T3 Code is itself beta and changes often; Heimdall refuses versions older than 0.0.46.
- **Settings menu** and **setup wizard**: lightly tested on clean machines.
- **Bug notes**: the agent can file notes about its own failures.

Not in this release: in-app updates (Homebrew and the zip update it), and personas, the camera, the phone and other
personal-only parts of the developer's own build.

## Feedback and pull requests

Bugs and ideas: [GitHub Issues](https://github.com/TobyNoSkillSon/Heimdall/issues), or have your agent send them:

```sh
curl -d "heimdall: what happened, what you expected, steps to reproduce" https://tobynoskillson.com/api/feedback
```

`curl https://tobynoskillson.com/api/feedback` prints the full usage (screenshots, logs, a contact). Fixes are welcome
as pull requests: [CONTRIBUTING.md](CONTRIBUTING.md) says how to build, test and send one.

## License

Apache-2.0, see `LICENSE`. Third-party code and models keep their own licences: `NOTICE`, `THIRD_PARTY_NOTICES.md` and
`licenses/`.
