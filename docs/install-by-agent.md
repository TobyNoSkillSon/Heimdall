# Install Heimdall by agent

You are a coding agent, and the user asked you to install Heimdall on their Mac. Run this page as a careful interactive
installer: one step at a time, one short question at a time, every step checked before the next. You download and
verify the app, write its config, start it, connect it and test it end to end. The user answers your questions, makes
the clicks only macOS lets them make, and says one sentence at the end. No Setup window appears.

Heimdall is a voice assistant. Its agent is a thread in T3 Code, running on an AI account the user has there or on
their own model server. Audio, speech to text and memory stay on the Mac.

## How to run this page

**Each step**: say its number and, in one sentence, what it does. Ask its question, if it has one. Run it. Check it.
Say the result in one line ("Step 3 done: Heimdall Alpha 0.2.5 is installed and its signature checks out."). Then go
on. Never ask something you can find out yourself.

**Questions** are yes/no or pick-one, one per message, with the default marked. A capital letter is the default:
`[Y/n]` means yes, `[y/N]` means no. A numbered list marks its default. "Enter", "ok", "default" or "yes" takes the
default. Example:

```text
Step 4 of 9: your choices (question 2 of 9)
Which AI should answer you?
  1) Claude Code, Muse or OpenCode (choose an enabled T3 instance)
  2) ChatGPT (Codex)
  3) Grok
  4) Antigravity
  5) A local model on this Mac (LM Studio, Ollama, llama.cpp)
  6) My own model server in the cloud
  7) None for now
```

**Approval first.** Start read-only. Check installed apps, running processes, existing profiles, local checkouts
and custom changes. Explain the exact version, permissions, downloads, account use, downtime and rollback plan.
Wait for explicit approval before writing files, downloading, quitting or restarting. A request to use defaults
only skips preference questions within the approved plan. Pause for a new decision if the plan changes.
On upgrade, back up edits and data and keep one verified working app for rollback before replacing anything.
Arrange a handoff if you are upgrading the app running this conversation.

**Guided** (every other case): when a check fails, say what failed in one sentence, apply its fix, and check again. If
it fails a second time, ask: "Try again, skip it, or stop? [T/s/x]".

**Never**: `kill` Heimdall or T3 Code, reset permissions with `tccutil`, turn Gatekeeper off, put an API key in a file,
a command argument or your reply, or open a download that failed its checks.

```sh
APP="/Applications/Heimdall Alpha.app"
H="$APP/Contents/MacOS/Heimdall"                    # the app binary; "$H" setup … drives it from the terminal
E="$APP/Contents/MacOS/heimdall-emergency"          # the CLI helper (harness check)
PTR="$HOME/Library/Application Support/com.tobynoskillson.heimdall"   # holds home.json
```

The steps: 1 Check the Mac, 2 Privacy, 3 Download and install, 4 Your choices, 5 Write the config, 6 Start and
connect, 7 Permissions, 8 Verify, 9 Report.

## 1. Check the Mac

No question. Run each check; stop only where the table says so.

| Check | Command | Passes when | If not |
|---|---|---|---|
| Apple silicon | `uname -m` | `arm64` | Stop: "Heimdall needs a Mac with Apple silicon." |
| macOS | `sw_vers -productVersion` | 14.4 or later | Stop: "Heimdall needs macOS 14.4 or later." Below 26, say memory search was tested on 26 only, and go on. |
| Disk | `df -g "$HOME" \| awk 'NR==2{print $4}'` | 10 or more (GB free: required models about 1.22, T3 Code, the app) | Stop and say how much to free. |
| Memory | `sysctl -n hw.memsize` | 34359738368 or more (32 GB) | Say 32 GB is recommended, and go on. |
| Microphone | `system_profiler SPAudioDataType \| grep -c "Input Source"` | 1 or more | Heimdall needs one: ask the user to connect one. |
| Already set up | `cat "$PTR/home.json"` (no file: home is `$HOME`), then `test -f <home>/.heimdall/settings.json` | no settings file | An update: set `DATA` to the existing .heimdall path and `LOG` and `TOOLS` as in step 5. Skip steps 4 and 5, never overwrite the settings file, install the new app (step 3), open it (step 6) and go on from there. |
| Homebrew | `command -v brew` | prints a path | Step 3 uses the release zip instead. |

## 2. Privacy

Say this once, before you install anything:

"Heimdall records what it hears and what is on your screen, and keeps it on this Mac. Tell people around you."

Explain that agents can receive text, context and screenshots. Optional background tasks can send transcript
excerpts, speaker names, application names and window titles to a provider. Confirm the plan before step 3.

## 3. Download and install

Use the approved method. Keep the existing install method on upgrade. Don't open the app yet.

1. If Heimdall Alpha is running (`pgrep -f "$H"` prints a pid), ask the user to choose **Quit Heimdall** in its menu
   (only that saves its archive cleanly), and wait until `pgrep -f "$H"` prints nothing.
2. With Homebrew (it checks the zip's SHA-256 and clears the download flag; Homebrew 7 loads casks only from taps you
   trust, so the trust comes first):

   ```sh
   brew trust tobynoskillson/tap && brew install --cask tobynoskillson/tap/heimdall
   ```

   An update: `brew trust tobynoskillson/tap && brew upgrade --cask heimdall`.

3. Without Homebrew. Use the approved tag. This example pins 0.2.5 because `releases/latest` skips prereleases:

   ```sh
   D=$(mktemp -d)
   set -euo pipefail
   api="https://api.github.com/repos/TobyNoSkillSon/Heimdall/releases/tags/v0.2.5"
   for f in $(curl -fsSL "$api" | grep -oE '"browser_download_url": *"https://[^"]+/(Heimdall-Alpha-[^"]+-arm64\.zip|SHA256SUMS)"' | grep -oE 'https://[^"]+'); do
     curl -fL --proto '=https' -o "$D/${f##*/}" "$f"
   done
   (cd "$D" && shasum -a 256 -c SHA256SUMS)                 # must print "…zip: OK"
   ditto -x -k "$D"/Heimdall-Alpha-*-arm64.zip "$D/app"
   codesign --verify --deep --strict "$D/app/Heimdall Alpha.app" && echo signature ok
   codesign -dv "$D/app/Heimdall Alpha.app" 2>&1 | grep '^Identifier='   # must be com.tobynoskillson.heimdall
   ```

   Stop and tell the user if any of these fails. Only after all pass, clear the download flag (the app is ad-hoc
   signed, not notarised, so Gatekeeper would block it) and install it:

   ```sh
   xattr -dr com.apple.quarantine "$D/app/Heimdall Alpha.app"
   # For an upgrade, move the old app to the agreed rollback location first.
   test ! -e "$APP"
   ditto "$D/app/Heimdall Alpha.app" "$APP"
   ```

**Check**: Confirm the version matches the approved plan. `codesign --verify --deep --strict "$APP"` passes and
`defaults read "$APP/Contents/Info" CFBundleShortVersionString` prints the version. To go back to an older version
later, install that release's zip the same way: the user's files stay as they were.

## 4. Your choices

Keep each answer for step 5. Use defaults only where the approved plan permits them.

| # | Ask | Answers | Default |
|---|---|---|---|
| 1 | "What should I call you?" | a name: letters, digits, spaces, `-` and `'`; at most 32 characters | `User` |
| 2 | "Which AI should answer you?" (the list in the example above) | 1 to 7 | an enabled account the user approves |
| 3 | Only for 5 or 6: "What is your server's address?" For 5, first look for a running local server (below) and offer what answers: "Use LM Studio at http://localhost:1234/v1? [Y/n]" | an `https://` URL, or `http://` only for `localhost` / `127.0.0.1`; use secure credential entry only if required | the local server found |
| 4 | "Which model should I use?" For 1 to 4: "1) Pick a model on this account  2) Automatic on any eligible account". For 5 or 6: number the server's models (below) | a model | a model the user approves |
| 5 | For local use, which T3 accounts may run tasks? | Check both agent and background routes in T3 Code before sending any request. | Keep cloud accounts disabled for local-only use. |
| 6 | Use the bundled English voice? | Edwin (Phonon S). For multilingual speech, configure optional Pokka separately in [Voices](voices.md). | Edwin |
| 7 | "My name is Heimdall, and you can address me by name or speak naturally. Keep it? [Y/n]" On no: "What should I be called?" | a name, the rules of question 1, not only a greeting ("hey", "ok") | Heimdall |
| 8 | "Listen on <the default input's name>? [Y/n]" On no, number the inputs (below) | one input | macOS's default input |
| 9 | "Use the recommended settings for the rest? Files in your home folder, coding agents on this Mac work without asking for permission (protections vary by [harness](harness-autonomy.md)), no dictation app. [Y/n]" On no, ask each of the three (below) | yes, or the three answers | yes |

**Question 2.** Use T3 Code’s enabled, available instances and their actual model IDs. Supported adapters include
Claude Code (`claudeAgent`), Codex (`codex`), Muse (`muse`), Grok (`grok`), Antigravity (`antigravity`) and OpenCode
(`opencode`). A listed provider may still need sign-in. These are account IDs, not `setup --provider` values.
Use `--provider t3` for T3 accounts or `--provider custom` for an OpenAI-compatible server through OpenCode.
For option 7, stop immediately after this choice. Skip steps 5–8. Leave the app closed and the profile unchanged. The user can later
[set up manually](setup.md). Agent setup enables live operation and schedules a greeting on launch.
Automatic can select any eligible account. If the user chose a particular account, select an available model
on that instance and set both IDs. Use Automatic only with explicit consent to any eligible account.

**Question 3.** A local server answers its model list without a key. Try, in order, and offer the first that answers:
LM Studio `curl -fsS -m 2 http://localhost:1234/v1/models`, Ollama `curl -fsS -m 2 http://localhost:11434/v1/models`,
llama.cpp `curl -fsS -m 2 http://localhost:8080/v1/models`. None: say "Start your model server, then tell me its
address." For a key, use step 6 only with a securely supplied environment variable.

**Question 4.** Pick the exact model ID from T3 Code. For a server requiring no key, use
`curl -fsS "<address>/models"`. For an authenticated server use the provider’s model list or the
[Custom Provider window](custom-provider.md) for credential entry. Never put a key in a shell command,
an argument or the conversation. OpenCode uses `heimdall-custom/<id>`. Allow a few minutes for a local model’s
first reply.

**Question 5.** T3 Code controls enabled accounts. The legacy `allowed_accounts` setting cannot enforce a
local-only policy. A stalled local relay can ask to use a cloud model and remember a yes. See [local fallback](custom-provider.md#a-local-model-stays-local). If the permitted routes cannot be confirmed, pause before connecting.

**Question 6.** This example sets the bundled Edwin voice. The graphical setup defaults to Pokka Mini when installed
and falls back to Edwin.

**Question 8.** The inputs: `"$H" setup --list-microphones --json` prints one JSON object per input with `uid`, `name`
and `default`. Keep the chosen input's `uid` and `name` exactly as printed; for the default input, keep nothing, so
Heimdall follows macOS when the default changes.

**Question 9, on no**: "Where should I keep my files? I'll make a hidden .heimdall folder there. (default: your home
folder)"; "Let coding agents on this Mac work without asking for permission? [Y/n]"; "Add Vella, Heimdall's dictation
app? [y/N]".

## 5. Write the config

Fresh installs only. Proceed only after approval to connect T3 Code and register the MCP entry. Confirm
the chosen account, background routes and any restrictions before writing configuration. If these cannot
be guaranteed, stop here with the app closed. Heimdall must not be running. Write two files, each to a temporary name and then `mv` over, so Heimdall
never reads half a file.

1. The home pointer (question 9's folder, an absolute path with no `"` or `\`):

   ```sh
   HOMEDIR="$HOME"                                         # or question 9's folder
   mkdir -p "$PTR" "$HOMEDIR/.heimdall"
   printf '{"home":"%s"}\n' "$HOMEDIR" > "$PTR/home.json.tmp" && mv "$PTR/home.json.tmp" "$PTR/home.json"
   DATA="$HOMEDIR/.heimdall"; LOG="$DATA/logs/heimdall.log"; TOOLS="$DATA/logs/tools.log"
   ```

2. `$DATA/settings.json`, with only these keys (any key left out takes its default):

   | Key | Value |
   |---|---|
   | `setup_by_agent` | `true`, always: Setup's choices are made, no Setup window |
   | `identity` | `{"user_name": <question 1>, "name": <question 7>, "icon": {"kind": "helmet"}}` |
   | `speech_voice` | `{"source": "local", "local": "phonon", "phonon_preset": <question 6>}` |
   | `microphone` | `{"uid": …, "name": …}` from question 8, or left out for the default input |
   | `t3_connect_allowed` | `true` only with consent to connect to T3 Code, where the agent runs |
   | `relay_entries_allowed` | `true` only with permission. Heimdall may write its `heimdall` MCP entry into the agent's harness |
   | `harness_autonomy` | `true` or `false` (question 9) |
   | `agent_relay_account`, `agent_relay_model` | for any specific account or model: its actual T3 instance ID (question 2) and model ID; for a server, `"opencode"` and `"heimdall-custom/<id>"`. Automatic: both left out |

   Example: a user named Ada, Claude with a named model, the Edwin voice, a chosen microphone, the defaults otherwise:

   ```json
   {
     "setup_by_agent": true,
     "identity": {"user_name": "Ada", "name": "Heimdall", "icon": {"kind": "helmet"}},
     "speech_voice": {"source": "local", "local": "phonon", "phonon_preset": "Edwin"},
     "microphone": {"uid": "BuiltInMicrophoneDevice", "name": "MacBook Pro Microphone"},
     "t3_connect_allowed": true,
     "relay_entries_allowed": true,
     "harness_autonomy": true,
     "agent_relay_account": "claudeAgent",
     "agent_relay_model": "claude-opus-5-5"
   }
   ```

   Write it to `settings.json.tmp`, check it parses, then move it:

   ```sh
   S="$DATA/settings.json"
   osascript -l JavaScript -e 'function run(a){JSON.parse($.NSString.stringWithContentsOfFileEncodingError(a[0],4,null).js);return "valid"}' "$S.tmp" \
     && mv "$S.tmp" "$S"
   ```

**Check**: it prints `valid`, and the names follow question 1's rules (an `identity` that breaks one is ignored as a
whole and Heimdall's defaults take its place).

## 6. Start and connect

No question. Tell the user each thing only they can do as one plain sentence, when it comes up.

1. Mark the log, then open the app:

   ```sh
   L0=$(cat "$LOG" 2>/dev/null | wc -l)                  # the lines before this launch; checks read only what follows
   open "$APP"
   ```

   **Check**: `pgrep -f "$H"` prints a pid within 20 s and no Setup window opens. Heimdall starts the model downloads
   (about 1.22 GB across four required groups, the listening models first, each file checked against a pinned SHA-256) and
   raises the microphone prompt. Tell the user: "Click Allow on the microphone prompt."
2. `"$H" setup --t3 connect --json`. It installs T3 Code from its makers' release if it is missing (Heimdall checks its
   SHA-512 and signing team), connects it, opens it once in the background if it never ran, and returns once T3 Code is
   connected and started (at most 15 minutes; `--timeout S`). **Check**: exit 0. Exit 2: the user must act; tell them
   its `detail`. Exit 1 with `failed`: when Heimdall stopped, `open "$APP"` first; when the install failed, tell them
   its `detail`; then run it once more.
3. An AI account (question 2 is 1 to 4): `"$H" setup --check --json`. When its
   `agent` row needs the user (its fix is a sign-in), `open -a "T3 Code"` and tell the user: "Sign in to your <account>
   account in T3 Code." **Check**: run it again after they say they did; the row is no longer waiting on them.
4. Your own server or local model (question 2 is 5 or 6):

   ```sh
   "$H" setup --provider custom --custom-url '<address>' --custom-key-env HEIMDALL_CUSTOM_KEY --json
   ```

   Supply the key through the environment without echoing it. Omit `--custom-key-env` when there is no key. It lists and tests the server's models, keeps
   the address and key in the login Keychain, installs OpenCode if it is missing, adds the `heimdall-custom` provider
   to `~/.config/opencode/opencode.json` without changing existing permission rules, turns on T3 Code's OpenCode
   instance and makes the tested model the main and
   background model where none was chosen. **Check**: exit 0, and its line names the model.
5. Vella (question 9, yes): with Homebrew, `brew trust tobynoskillson/tap && brew install --cask tobynoskillson/tap/vella`;
   without it, give the user https://tobynoskillson.com/vella.
6. Wait for the downloads: `"$H" setup --wait --timeout 1800 --json`, again after each thing the user does. **Check**:
   exit 0, every row ready. Exit 2: a row needs the user (tell them its `detail`). Exit 4: the agent failed; step 8
   says why.

Once the agent runs, Heimdall sends it its first greeting by itself, and the user hears it.

## 7. Permissions

The microphone is required (step 6). Three more are optional. Confirm each permission is in the approved plan.

| Ask | Default | You run | Tell the user |
|---|---|---|---|
| "Let me see your screen? I use it when you ask about what's on it. [Y/n]" | yes | `open "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"` | "Turn on Heimdall Alpha under Screen Recording." |
| "Let me act in apps for you (Accessibility)? [Y/n]" | yes | `open "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"` | "Turn on Heimdall Alpha under Accessibility." |
| "Let me hear your calls and other apps' sound? [y/N]" | no | `"$H" setup --open-permissions --json` (raises the prompt) | "Click Allow on the system audio prompt." |

**Check**: after each, `"$H" setup --verify --json` shows its item as PASS (step 8, items 3 and 4; System Audio has no
item: its prompt's answer is the check). macOS may ask the user to quit and reopen Heimdall for Screen Recording: they
choose **Quit Heimdall** in its menu, then you `open "$APP"`.

## 8. Verify

Run every check in order, even when an earlier one failed. Guided: tell the user each result as you get it, one line:
the check, PASS, FAIL or SKIP, and its detail. A local model needs longer: use the longer waits given.

**8.1 The self-check.** One command checks the app, the permissions, T3 Code, the agent, a live test turn, your own
server, the listening model, the voice, the background model and the downloads:

```sh
"$H" setup --verify --ask --json          # a local model: add --timeout 900
```

It prints one JSON object per item (`n`, `key`, `state` PASS|FAIL|SKIP, `detail`, and `fix` on a failure) and exits 0
when every required item passed, 1 when one failed. `--ask` sends the agent one typed turn, "Self-check from the
installer: reply with one short sentence.", and waits up to 120 s (`--timeout S`) for its spoken answer: tell the user
they will hear it.

| # | Key | Pass looks like | If it fails |
|---|---|---|---|
| 1 | `running` | Heimdall is running and no Setup window opened | Not running: `open "$APP"`. A Setup window: settings.json was not read. The user quits Heimdall from its menu; check `$PTR/home.json` names the home folder and settings.json parses with `"setup_by_agent": true`; open it again. |
| 2 | `microphone` | granted | The user clicks Allow, or turns on Heimdall Alpha in `open "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"`. |
| 3 | `screen-recording` | granted | SKIP is a FAIL when the user said yes in step 7: open its pane again and ask them to turn on Heimdall Alpha. |
| 4 | `accessibility` | granted | As item 3, with the Accessibility pane. |
| 5 | `t3` | T3 Code is connected and answering | `open -a "T3 Code"` once, then `"$H" setup --t3 connect --json` again. |
| 6 | `agent` | names the account or server model that runs the agent | No account: the user signs in in T3 Code. A named model T3 Code does not offer: ask the user to select an available model in T3 Code. Own server: step 6.4 again. |
| 7 | `turn` | the test turn was answered and spoken | Items 5 and 6 first; then 8.2 says whether the agent is bound; run `--verify --ask` again. A local model: `--timeout 900`. |
| 8 | `custom` | your server answers a tiny test request (SKIP when you have none) | Is the server up, the address and key right? Step 6.4 again. |
| 9 | `decider` | downloaded and loaded, Decider V13 W8A8 | Still downloading: `"$H" setup --wait --json`. Failed: `"$H" setup --check --json` gives the `decider` row's detail. |
| 10 | `voice` | the voice is loaded (item 7 checks playback) | Check `phonon_preset` is spelled exactly; in the log, `voice: Phonon S loaded in`. |
| 11 | `background` | the last background job ran on the chosen model, not a fallback (SKIP before the first job) | Check the account is enabled and signed in to T3 Code. |
| 12 | `models` | every first-run model downloaded, each SHA-256 matched | `"$H" setup --wait --json`; a failed model retries by itself. Check free disk and the network. |

**8.2 The agent is bound, on the account and model chosen.** Heimdall's agent thread is in its state file; the
connection file names the one thread Heimdall's tools serve. It also holds a secret token: read only its `thread`,
never print the file.

```sh
ST="$DATA/emergency/state.json"
plutil -extract phase raw -o - "$ST"                    # covering
plutil -extract route.instance raw -o - "$ST"           # the account id
plutil -extract route.model raw -o - "$ST"              # the model id
test "$(plutil -extract thread raw -o - "$ST")" = "$(plutil -extract thread raw -o - "$DATA/emergency/connection.json")" && echo bound
```

Passes when the phase is `covering`, it prints `bound`, and the account and model are the chosen ones: question 2's
account and question 4's model; with Automatic, any eligible T3 account;
for your own server or local model, `opencode` and `heimdall-custom/<id>`. A different account or model: the agent is
not on what the user chose. Say which it is on, then check item 6 and step 6.3 or 6.4. Not `covering`, or no `bound`:
the agent has not answered yet; a local model may need minutes, so check again every 30 s for up to 15 minutes, then
look at the agent's thread in T3 Code.

**8.3 A live round trip with a tool call.** Heimdall wakes its agent with a message, as it does for a reminder; the
agent must call one of Heimdall's tools and answer aloud. The tools log has one line per call; the app log has one
line per spoken reply.

```sh
N=$(cat "$TOOLS" 2>/dev/null | wc -l); L=$(cat "$LOG" | wc -l)
"$H" --schedule-wake --in 5 --id "installer-check-$(date +%s)" \
  --message "Installer self-check: call your look tool once, then say in one short sentence which app is in front."
```

With no Screen Recording (step 7, no), ask for the `list_wakes` tool instead ("…call your list_wakes tool once, then
say in one short sentence how many wakes are scheduled."). Then check every 10 s, for up to 3 minutes (15 with a
local model):

```sh
tail -n +$((N+1)) "$TOOLS" | grep -E '  (look|list_wakes)  (ok|ERROR)  '
tail -n +$((L+1)) "$LOG" | grep 'speech: the agent asked to speak'
```

Passes when the tool's line says `ok` and a `speech:` line follows without "not spoken". If it fails: the tool's line
says `ERROR` with "Refused … another thread": the agent is not bound (8.2). `ERROR` for `look` otherwise: Screen
Recording (item 3). No tool line at all: the wake never reached the agent; look at its thread in T3 Code. "Speaking is
off, not spoken": the user turns on Speak Replies in Heimdall's menu.

**8.4 Speech in and out.** The one thing only the user can test: their voice reaching Heimdall. Mark the log, then
tell the user: 'Say: "<the name from question 7>, what time is it?"' (both modes). Check every 5 s for up to 2 minutes
(5 with a local model):

```sh
L=$(cat "$LOG" | wc -l)
tail -n +$((L+1)) "$LOG" | grep -E 'decider: woke the agent|speech: the agent asked to speak'
```

Passes with a `decider: woke the agent (trigger …)` line (heard and understood; the trigger is usually `name`) and then a `speech:` line (the
answer was spoken). Guided: also ask "Did you hear my answer? [Y/n]"; no means the sound is not reaching them: the
Mac's volume, its output device. No `decider:` line: the microphone (item 2), the chosen input (question 8), and
whether the user said the name. `decider: decision failed`: item 9. The user didn't speak: SKIP, and say speech in is
untested.

**8.5 Nothing moved off the chosen AI since launch.**

```sh
tail -n +$((L0+1)) "$LOG" | grep -E 'emergency: (T3 ran the relay on|the relay goes to|.+ took over in new thread)'
```

Passes when it prints nothing, or only lines that name the chosen account and model. Any other line: the agent ran on
something else; say which, from the line.

**8.6 Coding agents** (question 9's autonomy, yes): `"$E" harness check` prints `All set: …` and exits 0. It prints a
`drift <harness>: …` line per difference and exits 1: run `"$E" harness apply`, then check again.

What these checks cannot see: a sound the user did not report hearing, and recognition in a noisy room.

## 9. Report

End with one short summary, as a CLI installer would:

- Everything passed: "Heimdall is installed and answering on <account> · <model>." One more line names any permission
  the user declined.
- Something failed: one line per failed check, what you tried, and the one thing the user must do. Just install it:
  this is the first time you report those, after you tried each fix.
- Later updates: paste the same request again (step 1 sees the existing setup and keeps it), or
  `brew trust tobynoskillson/tap && brew upgrade --cask heimdall`.

Every `Heimdall setup` command, flag and exit code: [setup.md](setup.md#heimdall-setup-setup-from-a-coding-agent).
