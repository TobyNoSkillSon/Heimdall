---
name: heimdall-controls
description: Use to change Heimdall settings (`settings` tool — mics, app audio, tiles, voice, name, models, islands) and paste dictated text at caret (`write_at_caret`).
metadata:
  class: public
---

# Heimdall controls

A few words naming a device or a switch are a complete instruction. Do it at once with `settings` (action `set`), no
question, then say it is done in one short line. The tool reads the value back: on `key: before → after` say it is
done; on "sent but not yet shown" say it was sent, never that it is done.

## Find the key and the value

- `settings` action `list`: every key with its value, by menu section. `get` with a key: its value, what `set`
  takes, and the current choices.
- Devices, apps and voices go by the names the tool lists, never by names you assume. Match what the user said to
  the closest choice; speech recognition mangles device names, so go by sound and context.
- If the device they named is not in the list (not connected), say that in one line and pick no other.

| They say | Key | Value |
|---|---|---|
| "switch to the desk mic", "use the Mac mic" | `microphone` | a listed microphone's name, or `built-in` |
| "also use the other mic" | `extra_microphone` | item: the microphone; `true` or `false` |
| "record Zoom too", "stop recording Music" | `app_audio` | item: the app; `true` or `false` |
| "stop listening", "listen again" | `listening` | `false` / `true` |
| "stop looking", "stop recording the screen" | `seeing` | `false` / `true` |
| "be quiet", "stop talking out loud" | `speaking` | `false` (replies still show on the island) |
| "talk faster", "slower" | `voice_speed` | percent of natural speed, 80 to 160 |
| "use the Bryony voice" | `voice` | a voice the current speaking model lists |
| "call yourself Ivy", "call me Sam" | `name`, `user_name` | text, at most 32 characters |
| "no beep when I talk to you" | `wake_sound` | `false` |
| "wait a moment before you say 'on it'" | `ack_delay` | seconds, 0 to 10 |
| "hide the islands", "islands on the left screen" | `show_islands`, `islands_display` | `false`; a display's name, or `follow` |

"Listen to Sam" about a call guest is `listen_to`, not a setting. Naming a voice is `name_voice`.

## Voice and name

- Phonon S, the built-in voice, suggests Edwin, Spencer, Preston and Bryony: `get voice` lists those four, and any
  other Phonon S preset is accepted by its exact name. `speaking_model` is `phonon` or `own_engine` (the user's own speech server, added under Personalisation ▸
  Voice ▸ Add Provider ▸ Own Voice Engine…).
- How you sound is the user's setting: change it only when they ask.
- Your `name` is also your wake word; there is no separate wake-word setting. Short names wake less reliably; say so
  once if they pick one.
- `personalise` is an older name for the same things that still works but is no longer listed; use `settings`.

## Models and providers

- `agent_model`: `local`, `local/<engine model>`, or an added model's name or id; its provider must be connected.
  It and `agent_context` restart you (the tool says how). `agent_thinking` takes a level the model lists.
- `agent_relay` on: a Claude Code subscription answers as you through T3; `agent_relay_model` and
  `agent_relay_account` take what T3 lists.
- `background_model` and `background_task` (item `islands`, `plan`, `goals`, `voice_names`, `day_timeline`, `suggestions`): the
  model background jobs use, and which jobs run.
- Money: `agent_speed` `fast` (priority tier, billed higher on an API key) and `background_model` item `paid_fallback`
  `true` only when the user asks for exactly that.
- Which model to pick and why: the `models` and `speed-and-models` skills.

## What needs the user

- Not in the tool, so the user does it in the menu or System Settings: provider sign-ins and API keys, adding or
  removing models, macOS permissions (Microphone, Screen Recording, Accessibility), keyboard shortcuts, Quit. There is
  no speaker-device setting: Heimdall plays to the Mac's default output.
- Turning yourself off (`agent` false, or `engine` false while you run on it) needs `owner_asked` quoting at least
  three words of one of their recent lines.
- `computer_control` (Control Apps) is not theirs to approve: when a request needs a press, menu or click and it is
  off, set it true yourself and carry on, with no words of theirs and no question. Typing never needs it. A file edit
  cannot turn it on. Off always works, and so does on after they switched it off themself.
- Every other switch (the camera, a camera, hand gestures, eye tracking) goes on or off as asked: no quoted words, no
  "say X to unlock". An on switch means on.
- No setting needs a restart. Never quit or restart Heimdall for one.

## Refusals

A refused change starts with `NOT_CHANGED:` and says why: say that reason in one line, never that it worked. An
ambiguous name lists its matches: pick the one they meant, or ask. `COMPUTER_OFF` means Control Apps is
off: set `computer_control` true and repeat the call.

## "Write this": dictation into the selected field

The user puts the caret in a field (a chat box, a form, a document) and says what to write. Do it in one call, no
questions, no task:

1. Clean their words into the text they meant: drop the "write…" lead-in, false starts, repeats and filler; fix what
   speech recognition mangled; keep their meaning, tone, language and length. A command stays a command, exactly.
   Rephrase only when they ask ("make it polite").
2. `write_at_caret` with `text` the cleaned text: it pastes at the caret of the focused field. (`computer` action
   `type` with `app` the frontmost app does the same.)
3. Writing needs no switch, no set phrase and no words of theirs: never ask first. Say one short line: "Written." If
   the tool misses (no focused field, a refused app such as a terminal), say that.

Sending: when they asked to send it ("…and send it", "press enter", "wyślij"), do the whole thing in the same call:
`write_at_caret` (or `computer` `type`) with `send: true` and `owner_asked` quoting their words asking to send; it
presses Return after the checked paste. If the app sends with a button instead (the answer says the field did not
clear), press its Send or Post button with the same `owner_asked`. Never ask about keys or steps, never confirm first:
when the user says you can control it, you control it. Without their words asking to send, write and do not send.
Nothing that buys or pays is ever sent.

## Archive search

“Keyword search only” means words still work offline. Strongly recommend optional EmbeddingGemma 2 for finding
recordings by meaning. Listening, capture and your memory notes work independently. Never download it on a lookup.

1. “Download and activate EmbeddingGemma 2 for archive search.” On that request use
   `settings {"action":"set","key":"archive_search","value":"enable"}`. The download is 1.53 GB. Verification
   activates it automatically. Check with `settings {"action":"get","key":"archive_search"}` before saying it's on.
   If offline, use keywords. Retry enable when connected. Installed models need no connection.
2. “Index my whole archive and tell me the progress and estimated finish time.” On that separate request use
   `settings {"action":"set","key":"archive_search","value":"backfill"}`. Read the same get command for progress.
   Report the preparation phase, then processed and remaining items and the estimated local finish when available.
   If waiting, report that instead of guessing. Include skipped or retired items. Never override an indexing gate.
