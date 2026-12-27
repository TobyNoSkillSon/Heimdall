# Transcription Engine Adapter (`transcription`)

- Capability key: `transcription` (`heimdall_engines::Capability::Transcription`)
- Settings item ID: `engine.transcription`
- Registered builtin ID: `parakeet` (`listen::BUILTIN_TRANSCRIPTION_ID`, registered by `app`)
- Live boundaries: `crates/listen/src/engine_pkg.rs`, `engine.rs` (`ListenEngine` live partials, 15 s window segments, turn finals, `push_batch`, `commit_before`, `transcribe_side`), `worker.rs` (`ListenWorker` live/side/correction/external lanes), and `verification.rs` (`VerificationWorker`).
- Minimal offline author fixture: `lab/engines-v1/transcription/` (`manifest.json`, `bin/engine`, `fixture.json`).

## Request fields (`type: "request"`)

Audio is sent in bounded windows of at most 240,000 samples (15 s at 16 kHz mono):

```json
{
  "pcm_b64": "<base64 of mono signed 16-bit little-endian PCM>",
  "sample_rate": 16000,
  "start_ns": 1000000000,
  "mode": "final",
  "stream_partials": true
}
```

- `pcm_b64` (`string`): standard RFC 4648 base64 of mono `i16` little-endian samples converted from finite `f32` in `[-1.0, 1.0]`.
- `sample_rate` (`u32`): always `16000`.
- `start_ns` (`u64`): window origin on the capture host clock.
- `mode` (`string`): `"partial"`, `"final"`, or `"side"`.
- `stream_partials` (`bool`): `true` when the source uses `PartialPolicy::Responsive`, `false` for `FinalOnly` or side decodes.

Privacy boundary: source IDs, application names, window titles, file paths, and personal vocabularies are never sent to external packages.

## Streaming partial chunks (`type: "chunk"`) and final result (`type: "result"`)

Chunk frame `data` (0..=64 chunks per request):

```json
{
  "partial": true,
  "text": "hello",
  "words": [
    { "text": "hello", "start_ns": 1000000000, "end_ns": 1150000000, "confidence": 0.88 }
  ]
}
```

Final frame `data`:

```json
{
  "final": true,
  "text": "hello world",
  "words": [
    { "text": "hello", "start_ns": 1000000000, "end_ns": 1150000000, "confidence": 0.96 },
    { "text": "world", "start_ns": 1160000000, "end_ns": 1320000000, "confidence": 0.94 }
  ]
}
```

Validation rules:
- `text` is a UTF-8 string up to 65,536 bytes with no NUL bytes.
- `words` (optional) has at most 2,048 entries; each word has non-empty trimmed `text` (<= 1,024 bytes, no NUL), monotonic `start_ns <= end_ns` within the window plus 640 ms seam tolerance (clamped to the window), and finite `confidence` in `0.0..=1.0` (defaults to `1.0` if omitted). Empty `words` may not contradict non-empty `text`.
- If `words` is omitted for non-empty `text`, words are split on whitespace and distributed across `[start_ns, end_ns]`.
- Streaming partials are emitted as `ListenEvent::PartialTranscript` only when `stream_partials` is `true` and never overwrite committed segments.

## Builtin profiles (`builtin: "parakeet"`)

A first-party profile manifest may replace `executable` with `"builtin": "parakeet"` and local `defaults`:
- `onset_snap` (`bool`, default `true`): enables or disables voiced/energy onset snapping on decoded words.
- `min_confidence` (`f32`, `0.0..=1.0`, default `0.0`): drops native words below the threshold.

`legacy` leaves the existing Parakeet Metal/Core ML settings and batched fast path completely untouched. Builtin assets stay in place.

## Safety, cancellation, and fallback

- Cancellation (`cancelled() == true`) aborts without falling back to native Parakeet and without invalidating the package.
- Malformed chunks or final replies call `heimdall_engines::invalidate(Transcription, "invalid transcription output")`.
- Any non-cancel external failure (invalid output or transport error) falls back immediately to the native recognizer for that window so live utterances and segments are never dropped.
