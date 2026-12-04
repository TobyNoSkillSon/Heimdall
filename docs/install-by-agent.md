# Install Heimdall by agent

You are a coding agent, and the user asked you to install Heimdall on their Mac. Do every step yourself. The user does
only what macOS reserves for them (permission clicks, a sign-in in T3 Code) and says one sentence at the end. Tell
them each of those as one plain sentence, when it comes up.

Heimdall is a voice assistant. Its own agent is a thread in T3 Code, running on the agent account the user already
has there. Audio, speech to text and memory stay on the Mac.

```sh
APP="/Applications/Heimdall Alpha.app"
H="$APP/Contents/MacOS/Heimdall"            # the app binary; `"$H" setup` drives Setup from the terminal
```

## 1. Check the Mac

| Check | Command | Passes when | If not |
|---|---|---|---|
| Apple silicon | `uname -m` | `arm64` | Stop: "Heimdall needs a Mac with Apple silicon." |
| macOS | `sw_vers -productVersion` | 14.4 or later | Stop: "Heimdall needs macOS 14.4 or later." Below 26, say memory search was tested on 26 only, and go on. |
| Disk | `df -g "$HOME" \| awk 'NR==2{print $4}'` | 8 or more (GB free: models about 5, T3 Code, the app) | Stop and say how much to free. |
| Memory | `sysctl -n hw.memsize` | 34359738368 or more (32 GB) | Say 32 GB is recommended and the models use about 4 GB, and go on. |
| Microphone | `system_profiler SPAudioDataType \| grep -c "Input Source"` | 1 or more | Say Setup can't finish without a microphone; ask them to connect one. |
| Already installed | `test -d "$APP" && defaults read "$APP/Contents/Info" CFBundleShortVersionString` | prints a version, or nothing | An older version updates in place in step 4. |

## 2. Ask only what you must

- First look: is T3 Code in `/Applications` or `~/Applications`, and is an agent account signed in there? If yes, don't
  ask anything.
- Otherwise ask one question: "Which AI subscription do you use: Claude, ChatGPT, Grok or Antigravity?" They sign in
  to it in T3 Code during step 5. With none, Heimdall still listens, transcribes and searches, but nobody answers;
  say so and go on if they want that.
- Tell them once, before installing: "Heimdall records what it hears and what is on your screen, and keeps it on this
  Mac. Tell people around you."
- Everything else takes Setup's defaults; the user changes them later in Heimdall's menu.

## 3. Download and verify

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

If the user asks for Homebrew instead: `brew install --cask tobynoskillson/tap/heimdall` does this step and the next
(it checks the zip's SHA-256 and clears the flag). Then go to step 5.

## 4. Install and start

1. If Heimdall Alpha is running, ask the user to choose **Quit Heimdall** in its menu (only that saves its archive
   cleanly); never `kill` it. `pgrep -f "$H"` prints nothing when it has quit.
2. `rm -rf "$APP"` (the bundle only; the user's files are in `<home>/.heimdall` and stay), then
   `ditto "$D/app/Heimdall Alpha.app" "$APP"`, then `codesign --verify --deep --strict "$APP"`.
3. `open "$APP"`. Passes when `pgrep -f "$H"` prints a pid within 20 s. Setup opens.

To go back to an older version, install that release's zip the same way: the user's files stay as they were.

## 5. Set up

```sh
"$H" setup --plan --defaults --json                  # show the user the plan in two lines: what downloads, what they click
"$H" setup --defaults --open-permissions --json      # applies it; installs T3 Code if missing, starts the model downloads
"$H" setup --wait --json                             # repeat after each thing the user does
```

`--defaults` installs T3 Code from its makers' release (Heimdall checks its SHA-512 and signing team), connects it,
and downloads the models, each checked against a pinned SHA-256. Exit 2 means a row needs the user: tell them its
`detail`, one sentence each, and open the pane for them:

| Row | Needed | Tell the user | Open for them |
|---|---|---|---|
| Microphone | yes | "Click Allow on the microphone prompt." | `open "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"` if they missed it |
| Screen Recording | to see the screen | "Turn on Heimdall Alpha under Screen Recording." | `open "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"` |
| Accessibility | to act in apps | "Turn on Heimdall Alpha under Accessibility." | `open "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"` |
| System Audio Recording | to hear calls | "Click Allow if you want it to hear your calls." | it is a prompt |
| Agent | for answers | "Open T3 Code and sign in to your <their subscription> account." | `open -a "T3 Code"` |

Screen Recording, Accessibility and System Audio are optional: ask once, and accept no. Never reset permissions with
`tccutil`, and never turn Gatekeeper off.

## 6. Confirm Heimdall answers

When `--wait` leaves only the `ready:phrase` row (exit 2), tell the user: "Say: Heimdall, show me what you can do."
Then run `"$H" setup --finish`. It passes with exit 0 and "the user said it: Setup is finished and the agent answers",
and the user hears a short demo.

## 7. Report

- All passed: "Heimdall is installed and listening." Name any optional permission they declined, in one line.
- Something failed: only the failed rows, each as its sentence above, and what you tried. Run `"$H" setup --check
  --json` again after the user acts.
- Remove `$D` when done. Updates later: paste the same prompt again, or `brew upgrade --cask heimdall`.

Full reference for every flag and exit code: [setup.md](setup.md#heimdall-setup-setup-from-a-coding-agent).
