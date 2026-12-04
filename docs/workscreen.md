# The work screen

"a second virtual screen where you could pull the Discord into that screen and then you could
physically click on the screen … and then type. If you're able to do that you are able to control any application
forever." Then: "it should be invisible to me in every sense of the word … in the worst case scenario you will not
fail, it will just take a little bit longer."

The `computer` tool's second way to act (docs/mcp.md, "Controlling apps"). Accessibility stays the first choice for
native apps; the work screen is for any app, and for web apps (Discord, Slack) whose accessibility tree is thin.

## What the agent does

| action | what happens | answer |
|---|---|---|
| `open` | the app's window moves to its own hidden screen | its picture (image) and numbered targets: `13 link "chat (text channel)"` |
| `see` | looks again | picture and targets |
| `click` | `target` from the picture, or `x`,`y` in its pixels (`button: right` for a right-click) | what changed: `title:`, `focus:`, `new:`, `gone:` |
| `type` | text into whatever has focus, one line, never Return | what changed |
| `key` | `return`, `esc`, `tab`, `up`, `cmd+k` … | what changed |
| `scroll` | `direction` up or down, at `target` or `x`,`y` | what changed |
| `done` | the window goes back where it was | where it went, and the check of the user's side |

While an app is on the work screen, `click` and `type` for that app act there. Target numbers stay with their control
across looks (a new control gets a new number). A Haiku-class model drove Discord to one message in #chat with eight
calls (lab/2026-11-14-virtual-screen-control/NOTES.md).

## How it works

- **The screen:** a `CGVirtualDisplay` (1280×800 at 1×, private API, what DeskPad and BetterDisplay use), one per app
  and at most five,
  placed off the top-right corner of the user's displays so it touches them at one corner point only (refused and removed
  if macOS puts it beside one). It exists only while the helper runs. A window must be on a screen that counts as
  visible: Chromium stops painting a window on a hidden Space (proved: the title changed, the picture did not).
- **Seeing:** the window's own pixels from the window server (`SLSHWCaptureWindowList`), whatever covers it; targets
  from its Accessibility tree (`AXManualAccessibility` set for Electron), merged, numbered in reading order.
- **Acting:** mouse and key events built as AppKit builds them (window number in field 51, the window-local marker in
  field 52, the point pre-flipped) and posted to that one process (`SLEventPostToPid`); an AppKit "application
  activated" event posted to the app alone makes its window key inside the app without making it the front app for
  the system. `open` spends the activation click Chromium wants on the empty title bar.
- **Full-screen apps:** the app is hidden, leaves full screen, moves, and is shown again on the work screen, so its
  window never draws on the user's desktop (measured 0 ms; 114 ms without hiding). `done` re-enters full screen only after
  The user has not typed for 1.5 s (macOS brings an app forward while it enters full screen); it waits up to 15 s, else
  answers that it will finish at his next pause. The sentinel gives the front back in the tick the app takes it.
- **Windows from another Space:** asking for an app's main window hands it over even when it sits on another Space;
  the Accessibility route now does the same (`mac.rs` snapshot), which is what failed on 14 Nov 09:06.

## Never surprising the user

- Every gate of the Accessibility route, checked in Rust (`workscreen.rs`) on what the helper last saw before anything
  is sent: refused apps (by name, then by bundle id once open), a window with a password field, a payment form or a
  title about passwords or payment, controls that buy or pay, and outward controls (send, post, delete, approve,
  install) only with `owner_asked` quoting his own words naming the label. `key return` (or Enter) in a text field is
  "send" and needs his words with "send"; Return or Space on a focused control is pressing it; Delete with no text
  field in focus deletes the selection and needs his words with "delete"; cmd and ctrl shortcuts are refused except
  moving, finding, selecting and copying ones (cmd+a, c, f, g, k, l, [, ], arrows). A click on a blank point within
  24 px of a control is judged as that control. Typed text never carries control characters (U+0003 is Enter to
  AppKit). Password fields are never cut from the target list, so their window is always refused. Seeing off turns the
  work screen off. Typed text is kept only as a digest in receipts; pictures are read once and deleted.
- The helper refuses the app the user is using right now (keys would reach his window).
- **The sentinel** (`Sentinel.swift`) runs through every step at 10 ms: his front app (window server), his Space, the
  topmost window on his displays. Each answer ends with what it saw ("the user's side unchanged (112 checks, 10 ms
  apart)"), `done` adds whether his front app and Space are the same as before the run, and every step is a line in
  `<data>/workscreen/runs.jsonl` (no typed text, no window contents).

## Safety after the 14 Nov freeze

On 14 Nov at 10:15 the stress suite, run on the user's Mac, made 48 virtual displays and its helper's exit removed them
all at once: the window server stopped answering every windowed app until he forced a restart
(Assistant/Research/2026-11-14-black-screen; the screen was also dark from a brightness key at 09:33). Since then:

- **Five work screens at most** (the user, 11:00: "five screens at the same time maximum … when there is six tasks that
  require a screen, then it's just going to wait"). Enforced in the helper (`Admission`, first come first served) and
  again in the display holder. A sixth `open` waits its turn up to ten minutes, then says so.
- **One display change at a time.** Only the display holder (`heimdall-workscreen-displays`, a small process of its
  own) makes or removes work screens, under one lock, each followed by a wait until the window server has answered
  under 250 ms three times in a row and at least 1 s has passed. Never a bulk removal: on `done`, on exit, on signals
  and when the helper dies (the holder sees its input close) the screens go one by one. Not preventable: if the holder
  itself is killed outright, macOS removes its screens at once; with the cap that is at most five.
- **The user's main display is never touched.** Its ID, size, resolution, refresh, position and mirroring are read before
  and after every step; any difference aborts the session and puts everything back. A work screen is placed only by
  its own origin, for this session.
- **The session's watcher** (`heimdall-workscreen-watch`): started beside the helper, gone when the session is (the user,
  11:02: no standing guardian, nothing at login, no phone messages). It talks to the window server only through a
  child it kills after 2 s. It trips when the helper dies with screens or windows out, its heartbeat is over 10 s old,
  the window server does not answer twice, or the main display changed: it stops the helper (TERM, then KILL after
  30 s), waits for the holder to remove the screens one by one however long that takes (the holder is never killed:
  that would remove its screens at once), then puts back the windows of its own session from the state files (each
  names its helper; a new helper at start repairs only a dead helper's). A pause of its own (the Mac slept) skips that
  tick. One helper per data folder at a time (a lock for its whole life), and the holder also counts work screens
  system-wide, so the cap of five holds even while an old helper finishes. Every step is a line in
  `<data>/workscreen/watch.log`; `lab/.../stress/watch_smoke.sh` checks this logic without any display.
- **Stress tests only in a macOS VM** (the Vault's standing rule, 14 Nov). `lab/.../stress/stress.py` refuses to run
  anywhere else; on the live Mac only a one- or two-screen check, with the user present and agreeing.
- **Proposed for Heimdall's screen recording (not changed):** `crates/screen/src/macos.rs` records every display
  ScreenCaptureKit lists, work screens included, and restarts on every display change. Skipping displays whose
  `CGDisplayVendorNumber` is 0x4844 and `CGDisplayModelNumber` 0x5653 (the work screen's own IDs) in the stream setup
  and in `capture_pause_reason`, and ignoring reconfiguration callbacks for them, takes about 15 lines.

## Failure is slower, never stranded

- One session per app, each with its own queue in the helper: apps run at the same time, one app's calls in order. A
  call that gets no answer in time is `WORKSCREEN_BUSY` (nothing sent twice); a helper that stops answering its
  status is stopped (`WORKSCREEN_STOPPED`) and its watcher puts the windows back.
- The helper writes a state file per window it holds. If it dies, the holder removes the screens one at a time (macOS
  moves the windows to the user's main display), and the watcher, or the next helper at start, hides each such app and
  puts the window back (full screen after a typing pause), under one lock so only one repairs. Heimdall quitting or
  crashing closes the helper's input: it puts everything back and exits. Control Apps off does the same. Hard limits:
  15 idle minutes, 2 hours.
- A hung app (it stops answering Accessibility) costs 1 s per message, not a hang; other apps go on. If its window
  cannot be moved back, removing its screen still returns it to the user's main display.

## Limits (measured 14 Nov 2026, MacBook Pro M5 Max, macOS 27.0.1)

Measured in a macOS 26.6.2 virtual Mac (8 cores, 16 GB) on 14 Nov, 17:22–17:46; the page is
lab/2026-11-14-virtual-screen-control/stress/index.html, the numbers `stress/report-notes.md`, the suite `stress.py`
(VM only). A virtual Mac is slower and its window server lighter than the real Retina Mac's; the five-screen check on
the real Mac, with the user there, is still to do.

- One to five screens: window server CPU 4 → 10.5 % of one core, GPU memory +37 MB per screen; an open 2.3–2.9 s, a
  look 40–64 ms, a click with its read-back about 0.8 s. A sixth open waits and opens once one is freed.
- Five removed one at a time with all cores busy and half the memory taken: 2.0 s each, the window server never
  slower than 18.5 ms. Removed all at once (the old behaviour): 5 → 383 ms, 16 → 1.0 s, 32 → 1.7 s, 48 → no answer
  for minutes (it cleared after about 3.5 minutes in the VM; on the user's Mac at 10:15 it never did).
- Six agents on five screens: 72 typed pieces, all whole, in order, in the right app; a step 0.7 s at the median,
  1.4 s at most, also under load. The stand-in's menu, popover, typing, drag, front app, Space, pointer, Dock,
  notifications and sound: unchanged, also with its app full screen.
- macOS refuses work screens at 10 Hz and 2 Hz; they run at 30 Hz.

## Files

- `crates/computer/src/workscreen.rs`: the gates, the helper process, the queue client.
- `crates/computer/workscreen/`: the Swift helper (`VScreenCore` pure logic with tests, `VScreenMac` system layer,
  `heimdall-workscreen`), bundled by `scripts/bundle_workscreen.sh` to `Contents/Helpers/heimdall-workscreen`.
- `lab/2026-11-14-virtual-screen-control/`: the prototype, its notes and evidence, and `stress/` (the stress suite).
