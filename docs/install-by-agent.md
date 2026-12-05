# Install Heimdall by agent

You are a coding agent, and the user asked you to install Heimdall on their Mac. You ask Setup's questions in chat,
write Heimdall's config files yourself, install what is needed and start the app. No Setup window appears. The user
answers your questions, makes the clicks only macOS lets them make, and hears the result. You finish with the
**Verify** checklist and report each line.

Heimdall is a voice assistant. Its agent is a thread in T3 Code, running on the agent account the user already has
there. Audio, speech to text and memory stay on the Mac.

```sh
APP="/Applications/Heimdall Alpha.app"
H="$APP/Contents/MacOS/Heimdall"                    # the app binary; "$H" setup … drives it from the terminal
E="$APP/Contents/MacOS/heimdall-emergency"          # the CLI helper (harness check)
PTR="$HOME/Library/Application Support/com.tobynoskillson.heimdall"   # holds home.json
```

The steps run in this order: 1 Check the Mac, 2 Privacy notice, 3 Download and install, 4 Ask, 5 Write the config,
6 Start and connect, 7 Verify, 8 Report.

## 1. Check the Mac

| Check | Command | Passes when | If not |
|---|---|---|---|
| Apple silicon | `uname -m` | `arm64` | Stop: "Heimdall needs a Mac with Apple silicon." |
| macOS | `sw_vers -productVersion` | 14.4 or later | Stop: "Heimdall needs macOS 14.4 or later." Below 26, say memory search was tested on 26 only, and go on. |
| Disk | `df -g "$HOME" \| awk 'NR==2{print $4}'` | 10 or more (GB free: models about 5, T3 Code, the app) | Stop and say how much to free. |
| Memory | `sysctl -n hw.memsize` | 34359738368 or more (32 GB) | Say 32 GB is recommended and the models use about 4 GB, and go on. |
| Microphone | `system_profiler SPAudioDataType \| grep -c "Input Source"` | 1 or more | Heimdall needs one: ask the user to connect one. |
| Already set up | `cat "$PTR/home.json"` (no file: home is `$HOME`), then `test -f <home>/.heimdall/settings.json` | no settings file | An update: skip steps 4 and 5, never overwrite the settings file, install the new app (step 3), open it, and go to step 7. |

## 2. Privacy notice

Say this once, before you install anything, and go on only when the user agrees:

"Heimdall records what it hears and what is on your screen, and keeps it on this Mac. Tell people around you."

## 3. Download and install

Releases are GitHub pre-releases, which `releases/latest` skips, so ask the API for the newest one:

```sh
D=$(mktemp -d)
api=https://api.github.com/repos/TobyNoSkillSon/Heimdall/releases?per_page=1
for f in $(curl -fsSL "$api" | grep -oE '"browser_download_url": *"https://[^"]+/(Heimdall-Alpha-[^"]+-arm64\.zip|SHA256SUMS)"' | grep -oE 'https://[^"]+'); do
  curl -fL --proto '=https' -o "$D/${f##*/}" "$f"
done
(cd "$D" && shasum -a 256 -c SHA256SUMS)                 # must print "…zip: OK"
ditto -x -k "$D"/Heimdall-Alpha-*-arm64.zip "$D/app"
codesign --verify --deep --strict "$D/app/Heimdall Alpha.app" && echo signature ok
codesign -dv "$D/app/Heimdall Alpha.app" 2>&1 | grep '^Identifier='   # must be com.tobynoskillson.heimdall
```

Stop and tell the user if any of these fails; never open a copy that failed. Only after all pass, clear the download
flag (the app is ad-hoc signed, not notarised, so Gatekeeper would block it):
`xattr -dr com.apple.quarantine "$D/app/Heimdall Alpha.app"`.

Install it, but do not open it yet:

1. If Heimdall Alpha is running (`pgrep -f "$H"` prints a pid), ask the user to choose **Quit Heimdall** in its menu
   (only that saves its archive cleanly); never `kill` it.
2. `rm -rf "$APP"` (the bundle only; the user's files live in `<home>/.heimdall` and stay), then
   `ditto "$D/app/Heimdall Alpha.app" "$APP"`, then `codesign --verify --deep --strict "$APP"`. Remove `$D`.

If the user prefers Homebrew: `brew trust tobynoskillson/tap && brew install --cask tobynoskillson/tap/heimdall` does this whole step (it checks the
zip's SHA-256 and clears the flag) and does not open the app.

To go back to an older version later, install that release's zip the same way: the user's files stay as they were.

## 4. Ask

Ask the questions below **one at a time, in this order**. Wait for each answer before the next. Read the question as
written, offer the choices, and say the default. The user may answer "default": take the default and go on. Keep each
answer for step 5.

| # | Ask | Key, in `<home>/.heimdall/settings.json` | Allowed values | Default |
|---|---|---|---|---|
| 1 | "What should I call you?" | `identity.user_name` | letters, digits, spaces, `-` and `'`; at most 32 characters, no leading or trailing space | `User` |
| 2 | "Pick a mark for the menu bar, and a name for me. The name is also the wake word." Offer the marks table below. | `identity.icon`, `identity.name` | a mark below; a name with the same rules as 1, not only a greeting ("hey", "ok") | helmet, `Heimdall` |
| 3 | "Which voice should I speak in?" Offer the voices below. | `speech_voice.phonon_preset` | one Phonon S voice, spelled exactly | the mark's voice; Edwin for the helmet |
| 4 | "Which microphone should I listen to?" List the inputs from the command below. | `microphone` | `{"uid": …, "name": …}` of one input, or left out | left out: macOS's default input |
| 5 | "Where should I keep my files? I'll make a hidden `.heimdall` folder there." | `home` in `$PTR/home.json` (not settings.json) | an existing folder, as an absolute path | the user's home folder, `$HOME` |
| 6 | "Which agent subscription do you use in T3 Code: Claude, ChatGPT (Codex), Grok, Antigravity, or none?" Then: "Which model should my agent use: Automatic, or a specific one?" | `agent_relay_account`, `agent_relay_model` | a T3 provider instance id and a T3 model id (below), or left out | left out: Automatic |
| 7 | "Do you want to use your own OpenAI-compatible server? If yes: its base URL, and its API key, or none." | none: a command in step 6 | `https://…`, or `http://` only for `localhost` / `127.0.0.1` | no |
| 8 | "Which model should run background jobs, such as Goals and the island agent?" | `background_model` | `{"provider": "t3:<instance>", "id": "<model id>"}`, or left out | left out: Claude Haiku 5.5 on `claudeAgent`; with your own server (question 7), the server's model |
| 9 | "How precise should my listening model be: 4-bit (1.37 GB, fastest), 8-bit (2.10 GB) or 16-bit (3.48 GB)?" | `decider_precision` | `"4bit"` (Decider V8), `"8bit"`, `"16bit"` (Decider V6) | `"4bit"` |
| 10 | "Should coding agents on this Mac work without asking for permission? A short deny list still blocks deletes outside your home folder, disk erasing, Keychain access and system settings." | `harness_autonomy` | `true` (Setup's Set Up), `false` (Leave as Is) | `true` |
| 11 | "Do you want dictation with Vella, Heimdall's dictation app?" | none: a command in step 6 | yes, no | no |
| 12 | "Heimdall can also see your screen, act in apps, and hear your calls. Which of these do you want: Screen Recording, Accessibility, System Audio Recording?" | none: clicks in step 6 | any of the three, or none | none |

### Marks (question 2)

A mark brings its own name and voice, unless the user names the assistant (question 2) or picks a voice (question 3).
Write the resolved name and voice explicitly in step 5 either way.

| Mark | `identity.icon` | Its name | Its voice |
|---|---|---|---|
| helmet | `{"kind": "helmet"}` | Heimdall | Edwin |
| sparkle | `{"kind": "symbol", "name": "sparkle"}` | Lumi | Lottie |
| leaf | `{"kind": "symbol", "name": "leaf"}` | Ivy | Everly |
| moon.stars | `{"kind": "symbol", "name": "moon.stars"}` | Selene | Bryony |
| bird | `{"kind": "symbol", "name": "bird"}` | Wren | Juniper |
| cat | `{"kind": "symbol", "name": "cat"}` | Felix | Hugh |
| hare | `{"kind": "symbol", "name": "hare"}` | Hazel | Pippa |
| flame | `{"kind": "symbol", "name": "flame"}` | Ember | Delia |
| bolt | `{"kind": "symbol", "name": "bolt"}` | Volta | Russell |
| crown | `{"kind": "symbol", "name": "crown"}` | Rex | Miles |
| eye | `{"kind": "symbol", "name": "eye"}` | Argus | Preston |
| atom | `{"kind": "symbol", "name": "atom"}` | Niko | Micah |

### Voices (question 3)

Phonon S's 25 voices: Edwin, Zoey, Juniper, Everly, Harper, Hadley, Delia, Maeve, Freya, Pippa, Elodie-Rose, Imogen,
Lottie, Bryony, Easton, Micah, Trevor, Russell, Preston, Miles, Alfie, Hugh, Spencer, Toby, Teddy. In that order: Edwin,
then US women, UK women, US men, UK men. Suggest Edwin, Spencer, Preston or Bryony if the user wants a short list.

### Microphones (question 4)

```sh
"$H" setup --list-microphones --json      # one JSON object per input: uid, name, default
```

Read the names to the user, marking the default. For the one they pick, keep its `uid` and `name` exactly as printed.
If they pick the default input, leave `microphone` out, so Heimdall follows macOS when the default changes.

### Account and model (question 6)

| They say | T3 provider instance id |
|---|---|
| Claude | `claudeAgent` |
| ChatGPT or Codex | `codex` |
| Grok | `grok` |
| Antigravity | `antigravity` |
| their own server (question 7) | `opencode` |

- If T3 Code is already installed, the instance ids on this Mac are the keys of `providerInstances` in
  `~/.t3/userdata/settings.json`; prefer those (a second Claude account has its own id).
- A model id is T3's id for it, such as `claude-opus-5-5` or `claude-haiku-5-5`. Set `agent_relay_account` and
  `agent_relay_model` only when the user names a specific model; otherwise leave both out (Automatic picks among
  the accounts T3 Code has). The user can change it later in Heimdall's menu, Agent ▸ Agent and Model.
- With none and no own server: Heimdall still listens, transcribes and searches, but nobody answers. Say so once.
- If they use more than one account, ask one follow-up: "Which of these may Heimdall use by itself?" Write the ids
  as `allowed_accounts` (a list). Default: left out, every account.

### Own server (question 7)

Keep the URL. Ask for the key only if the server needs one. The key never goes into a file, a command argument or
your reply: in step 6 it is passed in an environment variable for one command. If the user picks no main model or
background model, Heimdall makes the server's tested model both. See [custom-provider.md](custom-provider.md).

### Background model (question 8)

Suggest a small, fast model on the account from question 6, such as
`{"provider": "t3:claudeAgent", "id": "claude-haiku-5-5"}`. With their own server and nothing chosen here, step 6
sets it to the server's model.

## 5. Write the config

Write two files, each to a temporary name and then `mv` over, so Heimdall never reads half a file. Write only the
keys below; any key left out takes its default. Heimdall must not be running.

1. The home pointer, with the absolute path from question 5 (no `"` or `\` in it):

   ```sh
   HOMEDIR="$HOME"                                         # answer 5
   mkdir -p "$PTR" "$HOMEDIR/.heimdall"
   printf '{"home":"%s"}\n' "$HOMEDIR" > "$PTR/home.json.tmp" && mv "$PTR/home.json.tmp" "$PTR/home.json"
   ```

2. The settings file, `$HOMEDIR/.heimdall/settings.json`:

   | Key | Value |
   |---|---|
   | `setup_by_agent` | `true`, always. Tells Heimdall Setup's choices are made: no Setup window. |
   | `identity` | `{"user_name": …, "name": …, "icon": …}` from questions 1 and 2 |
   | `speech_voice` | `{"source": "local", "local": "phonon", "phonon_preset": "<voice>"}` from question 3 |
   | `microphone` | from question 4, or left out |
   | `decider_precision` | from question 9 |
   | `t3_connect_allowed` | `true`, always. Consent for Heimdall to connect to T3 Code, where its agent runs; without it nobody answers. |
   | `relay_entries_allowed` | `true`, always. Heimdall may write its `heimdall` MCP server entry into the coding agent its agent runs on. |
   | `harness_autonomy` | from question 10 |
   | `agent_relay_account`, `agent_relay_model` | from question 6, or left out |
   | `background_model` | from question 8, or left out |
   | `allowed_accounts` | from question 6's follow-up, or left out |

   A complete example (a user named Ada, the leaf mark with its own name and voice, a chosen microphone, Claude with
   a set model):

   ```json
   {
     "setup_by_agent": true,
     "identity": {"user_name": "Ada", "name": "Ivy", "icon": {"kind": "symbol", "name": "leaf"}},
     "speech_voice": {"source": "local", "local": "phonon", "phonon_preset": "Everly"},
     "microphone": {"uid": "BuiltInMicrophoneDevice", "name": "MacBook Pro Microphone"},
     "decider_precision": "4bit",
     "t3_connect_allowed": true,
     "relay_entries_allowed": true,
     "harness_autonomy": true,
     "agent_relay_account": "claudeAgent",
     "agent_relay_model": "claude-opus-5-5",
     "background_model": {"provider": "t3:claudeAgent", "id": "claude-haiku-5-5"},
     "allowed_accounts": ["claudeAgent"]
   }
   ```

   Write it to `settings.json.tmp`, check it parses, then move it:

   ```sh
   S="$HOMEDIR/.heimdall/settings.json"
   osascript -l JavaScript -e 'function run(a){JSON.parse($.NSString.stringWithContentsOfFileEncodingError(a[0],4,null).js);return "valid"}' "$S.tmp" \
     && mv "$S.tmp" "$S"
   ```

   An `identity` that breaks a name rule is ignored as a whole and Heimdall's defaults take its place, so check the
   names against question 1's rules before writing.

## 6. Start and connect

Run these in order. Tell the user each thing only they can do as one plain sentence, when it comes up.

1. `open "$APP"`. Passes when `pgrep -f "$H"` prints a pid within 20 s and no Setup window opens. Heimdall starts the
   model downloads (about 5 GB at 4-bit, each file checked against a pinned SHA-256) and raises the macOS microphone
   prompt. Tell the user: "Click Allow on the microphone prompt."
2. `"$H" setup --t3 connect --json`. It installs T3 Code from its makers' release if it is missing (Heimdall checks its
   SHA-512 and signing team), connects it and opens it once in the background if it has never run, and returns once
   Heimdall says T3 Code is connected and started (at most 15 minutes; `--timeout S`). Exit 2 means the user must act;
   tell them its `detail`. Exit 1 with `failed`: when Heimdall stopped, `open "$APP"` first; when the install failed,
   tell them its `detail`; then run it once more.
3. Agent account (question 6, not none): if T3 Code shows no signed-in account, `open -a "T3 Code"` and tell the user:
   "Sign in to your <subscription> account in T3 Code."
4. Own server (question 7, yes):

   ```sh
   HEIMDALL_CUSTOM_KEY='<key>' "$H" setup --provider custom --custom-url '<base URL>' --custom-key-env HEIMDALL_CUSTOM_KEY --json
   ```

   Leave out the variable and `--custom-key-env` when there is no key. It lists and tests the server's models, keeps
   the URL and key in the login Keychain, installs OpenCode if it is missing, adds the `heimdall-custom` provider to
   `~/.config/opencode/opencode.json` with every tool allowed (OpenCode's own `"permission": {"*": "allow"}`, so it
   never prompts), turns on T3 Code's OpenCode instance, adds `opencode` to `allowed_accounts` when that list is set,
   and makes the tested model the main and background model where none was chosen.
   Its models show as `heimdall-custom/<model>` under Custom in Agent and Model and in Background Tasks ▸ Model.
5. Vella (question 11, yes): with Homebrew (`command -v brew`), `brew trust tobynoskillson/tap && brew install --cask tobynoskillson/tap/vella`.
   Without it, give the user https://tobynoskillson.com/vella.
6. Optional permissions (question 12), one at a time:

   | Permission | You run | Tell the user |
   |---|---|---|
   | Screen Recording | `open "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"` | "Turn on Heimdall Alpha under Screen Recording." |
   | Accessibility | `open "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"` | "Turn on Heimdall Alpha under Accessibility." |
   | System Audio Recording | `"$H" setup --open-permissions --json` (raises the prompt) | "Click Allow on the system audio prompt." |

   Never reset permissions with `tccutil`, and never turn Gatekeeper off.
7. Wait for the downloads: `"$H" setup --wait --timeout 1800 --json`, repeated after each thing the user does. Exit 0
   means every row is ready; exit 2 means a row needs the user (tell them its `detail`); exit 4 means the agent
   failed (Verify items 5 and 6 say why).

Once the agent runs, Heimdall sends it its first greeting by itself, and the user hears it.

## 7. Verify

Run the checklist in order and tell the user each result as you get it: the item, PASS, FAIL or SKIP, and its detail.
On a FAIL, apply its fix, then run the checklist again.

```sh
"$H" setup --verify --ask          # exit 0: every required item passed; 1: one failed. --json: one object per line
```

It prints one line per item, `PASS|FAIL|SKIP <n> <key>: <detail>`, and a `fix:` line under each failure. `--ask` sends
the agent one typed test turn, "Self-check from the installer: reply with one short sentence.", and waits up to 120 s for its spoken reply;
tell the user they will hear it. Then run item 13 yourself. The log, for evidence, is
`<home>/.heimdall/logs/heimdall.log`.

| # | Key | Pass looks like | If it fails |
|---|---|---|---|
| 1 | `running` | Heimdall is running and no Setup window is open | Not running: `open "$APP"`. A Setup window: settings.json was not read. Have the user quit Heimdall from its menu, check `$PTR/home.json` points at the home folder and settings.json parses with `"setup_by_agent": true`, then open it again. |
| 2 | `microphone` | the permission is granted | The user clicks Allow, or turns on Heimdall Alpha in `open "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"`. |
| 3 | `screen-recording` | granted (optional) | Only if the user wanted it: open its pane (step 6) and ask them to turn on Heimdall Alpha. Declined is not a failure. |
| 4 | `accessibility` | granted (optional) | As item 3, with the Accessibility pane. |
| 5 | `t3` | T3 Code is connected and answering | `open -a "T3 Code"` once, then `"$H" setup --t3 connect --json` again. |
| 6 | `agent` | names the account or custom model that runs the main agent | No account: the user signs in in T3 Code. A chosen model T3 Code does not offer: quit Heimdall, remove `agent_relay_model` and `agent_relay_account` (Automatic), open it. Own server: run step 6.4 again. |
| 7 | `turn` | the test turn was answered (SKIP without `--ask`) | Fix items 5 and 6 first. Look for `agent: woke` in the log; run `--verify --ask` again. |
| 8 | `custom` | the own server answers a tiny test request (SKIP when none is set) | Check the server is up and the URL and key are right, then run step 6.4 again. |
| 9 | `decider` | downloaded and loaded; names the model, such as Decider V8 4-bit | Still downloading: `"$H" setup --wait --json`. Failed: `"$H" setup --check --json` gives the `decider` row's detail. Log: `decider: … loaded in`. |
| 10 | `voice` | Phonon S is loaded and the agent's reply was spoken | Log: `voice: Phonon S loaded in` and `speech: the agent asked to speak N words`. Check `phonon_preset` is spelled exactly and the Mac's volume is up. |
| 11 | `background` | the last background job ran on the chosen model, not a fallback (SKIP with no background model or no job yet) | Its `provider` must be `t3:<instance>` for an account T3 Code has and, if `allowed_accounts` is set, one in that list. Log: `Background tasks · <job>: <model> answered`. |
| 12 | `models` | every first-run model downloaded and its SHA-256 matched | `"$H" setup --wait --json`; a failed file retries by itself. Check free disk and the network. |
| 13 | harness check | `"$E" harness check` prints `All set: …` and exits 0 (only when question 10 was yes) | It prints a `drift <harness>: …` line per difference and exits 1: run `"$E" harness apply`, then check again. |

What these checks cannot see: whether the user can hear the voice in the room, and whether the wake word works by
voice. Ask the user to say "<name>, hello" and confirm they hear an answer.

## 8. Report

- All required items passed: "Heimdall is installed and listening." Name any optional permission they declined, in one
  line.
- Something failed: each failed item, what you tried, and what the user must do. Run `"$H" setup --verify` again after
  they act.
- Later updates: paste the same prompt again (step 1 sees the existing setup and keeps it), or
  `brew upgrade --cask heimdall`.

Every `Heimdall setup` command, flag and exit code: [setup.md](setup.md#heimdall-setup-setup-from-a-coding-agent).
