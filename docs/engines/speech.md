# Speech Engine Adapter (`speech`)

Public 0.2.5 bundles Phonon S (Edwin, English). Setup offers optional multilingual Pokka Mini by default and Pokka Full. The Drama 3 profile below is personal-only. See [voices](../voices.md).

[Install or build a voice package](voice-packs.md) · [Cloning and consent](cloning.md)

Capability key: `speech` (`heimdall_engines::Capability::Speech`).
Settings item ID: `engine.speech`.
Reserved option: `legacy` (preserves all existing `VoiceChoice` settings and providers: `drama3`, `phonon:<preset>`, `elevenlabs:<id>`, `own:<id>`).
Catalog packages use option IDs `pkg:<manifest id>`.

## External Wrapper Protocol (v1 NDJSON)

External speech packages run as one local subprocess per active package over private UTF-8 NDJSON `stdin`/`stdout` (no shell invocation). Every frame has `v: 1`, `id` (string), `type`, and `data` (object).

### 1. Handshake

Host sends:

```json
{"v":1,"id":"hello-1","type":"hello","data":{"capability":"speech"}}
```

Engine replies:

```json
{"v":1,"id":"hello-1","type":"ready","data":{"capability":"speech"}}
```

### 2. Synthesis Request

Host sends one normalized sentence per request with only required inputs (no file paths, credentials, or private reference clips):

```json
{"v":1,"id":"req-1","type":"request","data":{"text":"Your build finished with no errors.","language":"en","voice":{"rate":1.0}}}
```

Request `data` fields:

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `text` | string | yes | Non-empty plain spoken sentence, `<= 32768` bytes |
| `language` | string | yes | Lowercase language tag (`"en"`, `"pl"`, 2–16 ASCII chars) |
| `voice` | object | yes | Safe voice settings object |
| `voice.rate` | number | yes | Desired playback speed multiplier (clamped `0.8`–`1.6`) |
| `voice.id` | string | no | Optional safe voice ID hint (`<= 64` chars, no path separators) |
| `voice.preset` | string | no | Optional safe preset name (`<= 64` chars, no path separators) |
| `voice.direction` | string | no | Optional validated delivery direction |

### 3. Streamed PCM Replies (`chunk` and `result`)

The engine replies with zero or more `chunk` frames followed by one terminal `result` (or `error`) frame carrying the same `id`:

```json
{"v":1,"id":"req-1","type":"chunk","data":{"pcm_b64":"...","sample_rate":24000,"channels":1,"encoding":"pcm_s16le"}}
{"v":1,"id":"req-1","type":"result","data":{"sample_rate":24000}}
```

Reply `data` fields:

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `pcm_b64` | string | yes on `chunk`; optional on `result` | Base64 mono signed 16-bit little-endian PCM (`s16le`), even decoded byte count |
| `sample_rate` | integer | yes whenever PCM is present | `8000`–`192000` Hz; must stay constant across the sentence |
| `channels` | integer | no | If present, must equal `1` |
| `encoding` / `format` | string | no | If present, must be `"pcm_s16le"` or `"s16le"` |
| `speed_applied` | boolean | no | Default `false` (host applies WSOLA stretch to `voice.rate`). Set `true` if the engine already applied `voice.rate` so the host skips WSOLA; must stay constant across the sentence |

The host resamples streamed PCM continuously to `44100` Hz and applies pitch-preserving WSOLA time-stretching (unless `speed_applied: true`), announcing `SpeechPacket::Sentence` right before the first playable `SpeechPacket::Audio` packet.

### 4. Cancellation

Host cancels an in-flight request by ID:

```json
{"v":1,"id":"req-1","type":"cancel","data":{}}
```

The engine stops generating and replies with an `error` frame (`{"code":"cancelled","message":"cancelled"}`) or exits cleanly on stdin EOF.

## Validation, Invalidation, and Fallback Rules

- **Bounds**: `sample_rate` in `8000..=192000`; decoded PCM per chunk `<= 2 MiB` (`2_097_152` bytes, fitting within the 4 MiB NDJSON frame cap); total sentence duration `<= 60.0` seconds; total decoded samples across `chunk` + `result` must be `> 0`.
- **Generic invalidation only**: on malformed, inconsistent, oversized, or empty output, the speech adapter calls `heimdall_engines::invalidate(Capability::Speech, reason)` using only static generic reasons (`"invalid speech output"`, `"invalid speech sample rate"`, `"empty speech output"`, `"invalid speech profile"`). Raw user text, file paths, and wrapper strings are never passed.
- **No fallback on cancel**: cancellation returns immediately without invoking fallback or invalidation.
- **No duplicate audio**:
  - A transport or validation failure **before** the first `SpeechPacket::Audio` is emitted falls back cleanly to the legacy voice for that sentence.
  - A transport or validation failure **after** the first `SpeechPacket::Audio` is emitted stops that sentence without replaying it. Remaining sentences in the line fall back if the external engine is no longer active.
- **Output errors**: downstream playback errors propagate without fallback or engine invalidation.
- **One routing point**: a custom speech engine says Heimdall's reply lines, entered once per line (`app` `bridge::speech::LazySynth`, or `speak::engine::ExternalSynthesizer`). The Speaking ▸ Voice preview plays the chosen package while it is active (`bridge::voice_preview`), with its sample cached per package content so a re-approved package never replays an old sample. Lines with an explicit voice keep it: Loki's lines, per-voice samples rendered for a named preset, the lighter voice, voice-bank lines and every fallback. Drama 3's `speak_line` never calls the engine itself, so a fallback cannot loop back into it and Jarvis's voice-bank fill always records Jarvis.
- **No heavyweight load**: while an external speech engine is active, Drama 3 (Jarvis) is not kept resident for replies (`jarvis_wanted` is false); it loads only for an explicit Speed sample of Jarvis or persona mode.
- **Architecture independence**: any architecture (MLX, ONNX, CoreML, PyTorch, llama.cpp, etc.) can implement a speech engine by supplying its own executable speaking this NDJSON + s16le PCM contract without sharing host tensor layouts.

## First-Party Builtin Profiles (`phonon` and `drama3`)

First-party profiles live in the same `<data_root>/engines/<id>/manifest.json` catalog using `"builtin"` instead of `"executable"`. The personal build registers both providers. The public build registers only Phonon S.

- `"phonon"` (`speak::engine::BUILTIN_PHONON`)
- `"drama3"` (`speak::engine::BUILTIN_DRAMA3`)

Built-in assets stay where installed (`models/phonon-31m-en`, `models/drama3`). Profile `defaults` stay local and are never sent over the phone settings wire.

### `phonon` Builtin Manifest

```json
{
  "schema": 1,
  "id": "builtin.phonon.edwin",
  "title": "Phonon S · Edwin",
  "capability": "speech",
  "protocol": 1,
  "builtin": "phonon",
  "assets": [],
  "defaults": {
    "preset": "Edwin"
  }
}
```

Supported `defaults` fields:
- `preset` (or `voice`): Phonon S preset name (`<= 64` chars, no path separators). If omitted, uses the saved legacy `VoiceChoice::phonon_preset`.
- `sample_text` (or `sample.text`): optional preview text override (`<= 512` bytes).

### `drama3` Builtin Manifest (Externalized Jarvis Configuration)

```json
{
  "schema": 1,
  "id": "builtin.drama3.jarvis",
  "title": "Drama 3 · Jarvis",
  "capability": "speech",
  "protocol": 1,
  "builtin": "drama3",
  "assets": [],
  "defaults": {
    "voice": "jarvis",
    "generator": "drama3-cc639e27-exact-jarvis-v1",
    "direction": null,
    "reference": {
      "key": "jarvis",
      "audio_file": null,
      "transcript_file": null,
      "codes_file": null
    },
    "sample": {
      "text": "This is how fast I will speak from now on.",
      "direction": null,
      "rate": 1.0
    },
    "sampling": {
      "temperature": 1.0,
      "top_k": 30,
      "top_p": 0.9
    },
    "use_voice_bank": true
  }
}
```

Supported `defaults` fields:
- `voice`: logical voice ID (defaults to `"jarvis"`).
- `generator`: clip metadata generator ID (defaults to `speak::drama3::GENERATOR`).
- `direction`: optional default delivery direction validated by `speak::drama3::valid_direction`.
- `reference`: optional local reference configuration kept **outside app code and outside source control**:
  - `key`: logical voice key (defaults to `"jarvis"`).
  - `transcript` or `transcript_file`: inline transcript or path to a local regular `.txt` file (`<= 4096` bytes, no `..` traversal or symlinks).
  - `audio_file`: optional path to a local regular `.wav` file (no `..` traversal or symlinks).
  - `codes_file`: optional path to a local regular `.codes.safetensors` file passed to the Drama 3 worker (no `..` traversal or symlinks).
  - When all file fields are `null` or omitted, installed Drama 3 assets resolve in place.
- `sample`: optional preview/speed sample configuration (`text`, `direction`, `rate`).
- `sampling`: optional decoding defaults (`temperature`, `top_k`, `top_p`).
- `use_voice_bank`: optional boolean controlling whether Jarvis's pre-recorded bank clips apply (defaults to `true` only for `"jarvis"` without a custom reference override).

The public catalog excludes the Drama 3 provider. Old personal voice choices fall back to Phonon S.

## Minimal Author Fixture and Templates

Deterministic no-model examples live in `lab/engines-v1/speech/`:

- `lab/engines-v1/speech/example.tone/` — valid v1 external speech package (`manifest.json` + stdlib Python `bin/speech-fixture`) streaming deterministic mono s16le PCM with real cancellation and deterministic test fault directives.
- `lab/engines-v1/speech/builtin.phonon.edwin/manifest.json` — first-party `phonon` builtin profile template.
- `lab/engines-v1/speech/builtin.drama3.jarvis/manifest.json` — first-party `drama3` builtin profile template with Jarvis defaults/reference/sample structure and no private sample files in the repository.
