# Changelog

## 0.2.2 (13 Dec 2026)

**Memory search on a new index.** Search over what Heimdall saw and heard now runs on one new index, built as you
record, with better matches for screens and sounds. After the update, Heimdall moves your earlier history into it once,
in the background; search finds older moments again as that pass gets to them.

**Recording writes far less to disk.** Screen and camera samples are written once, to one file per stretch of time, and
audio is kept in its final 16-bit form from the start, instead of being copied between databases.

**Updating reconnects T3 Code in one click.** The app is ad-hoc signed, so after an update macOS no longer lets it
read the saved T3 Code connection. Setup now opens once on Connect T3 Code; click Connect and the agent answers again.
Before, the agent went quiet behind a "Saved key unreadable" notice.

**Setup downloads three models at once,** the listening ones first, so Heimdall can hear you sooner.

**Your agent installs it, and checks it.** The install guide for agents is interactive: it asks before it acts, then
runs a checklist that tests the install end to end and says the fix under each failure.

**Your own model server, more reliably.** A relay on OpenCode with a local model binds like the other agents, waits up
to 20 minutes for a slow first turn, and says what to do when it is refused. A local relay never moves to a cloud model
by itself: when it stalls, Heimdall asks you once, and remembers a yes. OpenCode titles threads with your local model.

**Secrets asked in the notch.** When the agent needs a password or key, Heimdall shows a secure card in the notch. The
value goes to the agent through a one-use file and is never logged, archived or shown in the conversation.

**Job islands show their work:** the plan step, recent actions, counts, a progress line and an estimated finish. A job
island stays while its background work runs and leaves within a minute of the result. Copy on an island copies the
rendered page, not a file link.

**Fixes.** A message sent while the agent is working steers into its current turn. Sending a line clears speech the
decider had pending. Talking over Heimdall stops it only when the speaker check agrees. A line you pushed through with
the hotkey shows as your bubble. Replayed lines keep their real time. Long texts no longer crash the embedding worker.
Heimdall wakes the Mac less when nothing changes, and Quit works from a plain quit event on macOS 27.2.

## 0.2.1 (5 Dec 2026)

**Setup's Vella and Arsenal installs work on Homebrew 7.** Homebrew 7 loads casks only from taps you trust, so Add
Vella and Add Arsenal were refused ("untrusted tap"). Setup now runs `brew trust --tap tobynoskillson/tap` before the
install; your click on Add is the consent. An older Homebrew without `brew trust` installs as before.

## 0.2.0 (4 Dec 2026)

**One agent, through T3 Code.** Heimdall now hands every conversation to an agent thread in
[T3 Code](https://github.com/pingdotgg/t3code) instead of running its own. Use the agent account you have there:
Claude Code, Codex, Grok or Antigravity. If T3 Code is missing, Setup downloads it from its makers and checks their
signature; Heimdall never ships a copy. The helpers Heimdall starts for a job are T3 Code threads too, so you can open
any of them and read what it did.

**Updating from 0.1.0-alpha.2 keeps your data.** Same app, same folder, same settings. Your conversation with the old
built-in agent is carried into the new conversation record at the first launch, and the old files are left as they
were, so 0.1.0-alpha.2 still opens them if you go back. Setup opens once, on Connect T3 Code.

**Removed: the built-in agent.** The bundled Node and Pi runtime, the API providers and their keys (ChatGPT, OpenCode
Go, Anthropic) and the local language engine are gone. Keys you saved stay in your Keychain, untouched.

**Your own model server, through T3 Code.** Agent and Model ▸ Custom Provider… takes any OpenAI-compatible endpoint
(a gateway, a self-hosted model, a server on this Mac): paste its URL and, if it needs one, its key. Heimdall checks
it, installs OpenCode if it is missing and turns it on in T3 Code, and its models serve the agent and the background
tasks.

**Your agent installs it.** Give your coding agent the prompt in the README: it follows
[docs/install-by-agent.md](docs/install-by-agent.md), asks Setup's twelve questions in chat, writes the config with
`"setup_by_agent": true` and starts Heimdall with no Setup window. `Heimdall setup --verify --ask` then runs a numbered
checklist (permissions, T3 Code, the agent, a typed test turn, your own server, the decider, the voice, the background
model) with a fix under each failure.

**Your own model server in Setup and in every picker.** Connect T3 Code has a row for it, and Background Tasks ▸ Model
ends with Custom Provider… too. Connecting it runs OpenCode without permission prompts, adds it to the allowed accounts
when you keep that list, and makes the server's model the agent's and the background tasks' when none is chosen. A
background job on a Custom model never moves to another account: if it cannot run, it pauses and the agent is told.

**Pick the agent's model at a glance.** Agent and Model lists every account and model T3 Code offers, each with its
maker's mark (Claude, ChatGPT, Grok, Gemini, Antigravity, Custom), and the same picker chooses the background tasks'
model.

**Decider V8.** The wake decision runs Decider V8 in 4-bit, downloaded at Setup from
[Toby-NoSkillSon/heimdall-d1-v8](https://huggingface.co/Toby-NoSkillSon/heimdall-d1-v8). The 8-bit and 16-bit choices stay
Decider V6.

**Your voice wakes it from the first day.** A voice print now counts only once it has matched you: until then any
voice may wake Heimdall, and a print carried over from 0.1.0-alpha.2 starts unmatched, so an update never silences
you.

**Setup.** Connect T3 Code finds the coding agents T3 Code finds and writes Heimdall's entry into each with that one
click; the button says Continue once the agent can answer. Homebrew installs show their steps and every download is
HTTPS. A copy opened from outside Applications offers to move itself there.

**Approval grants.** Clicking an option on Heimdall's question card approves the one action it names.

**No agent account yet?** Setup says what to sign in to in T3 Code. Listening, the archive, memory search and islands
keep working meanwhile; the agent answers once an account is there.

**Islands you can read at a glance.** Goals shows the road ahead; Scheduled sits on one midnight scale; a Crew island
shows the helpers at work; job islands show what each task is doing. A task whose agent session still has work running
stays open until it really finishes, so its island never disappears early and its result always arrives.

**Write where the cursor is.** Say "write ..." and Heimdall puts the words at the caret, checks the field first and
reads it back; "send" presses Return only when you asked for it.

**Forget a stretch of the screen recording.** Ask Heimdall to forget a time range and the screen images in it are
removed.

**Steadier conversation.** Your words are held while the agent's thread compacts, never lost; a stopped background job
is said plainly and its task stays open.

**Quieter speech.** Heimdall never reads out links, paths, ids or code.

**Viewer.** A page never changes under you; an open page marks a new version.

**Lighter at rest.** The menu bar icon redraws only when it changes.

**The Homebrew cask is now `heimdall`.** `brew trust tobynoskillson/tap && brew install --cask tobynoskillson/tap/heimdall`. An install under the old
name, `heimdall-alpha`, moves to `heimdall` at the next `brew update` (or run `brew migrate --cask heimdall-alpha`);
the app, its folder and settings stay as they are.

### Known limits

- macOS asks for the microphone, screen and accessibility again after this update, because the app is ad-hoc signed.
- T3 Code is beta and changes often; Heimdall refuses versions older than 0.0.46. Cursor is not offered; OpenCode
  runs only as the Custom provider's route.
- Without an agent account in T3 Code, Heimdall listens and records but nobody answers.
- After going back to 0.1.0-alpha.2, it cannot read the T3 Code connection this version made ("Saved key unreadable ·
  T3"); connect again there.
- Messages still waiting for the old agent when it was replaced are not carried over.
- Setup no longer offers Arsenal: it only gave Arsenal's tools to the removed built-in agent.

## 0.1.0-alpha.2 (14 Nov 2026)

What changed since alpha.1, in plain words.

**Works below macOS 27.** In alpha.1 the wake decider's and memory search's GPU code needed macOS 27, so on older
systems Setup never finished. Both are now built for macOS 14.4, the app's stated minimum, and were tested on
macOS 26.6. Below macOS 26, speech recognition runs on its Core ML fallback; macOS 14.4 and 15 were not tested.
Memory search is recommended on macOS 26 or later.

**No password dialogs.** Heimdall reads its saved keys without ever asking macOS to show a Keychain prompt. If a key
cannot be read (for example after an upgrade from alpha.1), a pill says "Saved key unreadable" and asks you to
"re-enter the key in Settings ▸ Providers", instead of the app freezing behind a dialog.

**General system prompt and public skills.** The agent's system prompt and the skills that ship are general text,
the same in every install: no user-specific instructions ship.

**Permissions after an update.** After an update, Heimdall asks again for a permission macOS dropped, or points to
System Settings.

**Better memory search.** Searching what you saw and heard is faster, and a small reranking model (Qwen3-Reranker-0.6B,
downloaded at first run, 1.2 GB) puts the best matches first. If it is missing or the Mac is short of memory, search
keeps working: results keep plain similarity order, or, when meaning search is paused for memory, come from a
search by words and the agent is told so.

**Your name, not the developer's.** Prompts, notices and spoken lines name you by the name you set in
Personalisation, or "the user" until you set one. A test fails if a prompt names the developer.

**Talking over Heimdall.** Speaking over a reply stops it more reliably, including with AirPods. On calls with Listening mode
on, only you, the guest you asked Heimdall to listen to, or a voice it has not named yet can stop it. Playback from the Mac's speakers is no longer mistaken for
you.

**Tasks for coding agents.** Finished tasks close themselves. Approvals from sub-agents reach you, sends always land,
and one card can archive several threads. When the Claude Code subscription route fails on a sign-in or quota, it
continues the same thread once the account works again.

**Floating islands and the viewer.** Pages in the viewer pinch-zoom, can ask for their size, keep the size you gave
them, and support copy, select-all and Search With Google. Finished job islands leave a minute after their result;
report islands stay. A setting pins the islands to one display.

**Controlling apps.** A new, off-by-default Control Apps switch lets the agent press buttons and type in other apps
through Accessibility. You turn it on in the menu; the agent can turn it on only when you ask for it in words.

**Crewmates.** The agent can keep permanent workers, one per ongoing project, each a T3 thread it briefs, schedules and checks on for you.

**Also new:** a memory folder of small notes the agent keeps; a secret field in the composer whose text reaches the
agent only as a file path; goals that complete on your yes; a log line with its source for every event.

**Setup.** The Getting ready page keeps the "say the phrase" card in view. Setup now explains the Developer Tools
exemption that makes agents' new programs start faster (docs/setup.md).

**Under the hood.** About 33,000 lines of dead code removed in the 14 Nov cleanup, with roughly 14 bugs fixed, each
with a test. Over 4,000 automatic tests passed on this release's source.

**Docs.** The documentation was rewritten and consolidated; `docs/condensed-technical-explanation.md` is the short
version of how Heimdall is built.

Not in this release: the iPhone companion (planned for the next public build).

Install or upgrade: `brew upgrade --cask heimdall-alpha`, or download the zip from the release. The in-app updater
stays off in this alpha.

## 0.1.0-alpha.1 (5 Nov 2026)

First public alpha.
