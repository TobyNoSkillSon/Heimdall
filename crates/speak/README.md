# speak: speech synthesis and playback

Heimdall's voice output: Phonon S, optional Pokka, the streaming-voice seam, the
speech queue, CoreAudio playback with route recovery, speed change, and GPU failure recovery.

Read this when: you change how replies are synthesized or played, the playback hooks, output-device handling, voice
speed or the TTS model assets.
Code: `crates/speak/src/`; the app's voice routing is `crates/app/src/speech_voice.rs`.

## Modules

| Path | Owns |
|---|---|
| `lib.rs` | `SpeechQueue`, `Synthesizer`, `AudioOutput`, `WavOutput`, `SpeechPacket`, `PlaybackStream`, `Cancellation` |
| `onnx.rs` | text preprocessing, `chunk_text`, `write_wav_file` |
| `playback.rs` | `CoreAudioOutput`, prebuffering, underrun handling, route recovery, the speaking, spoken-text and level hooks, `set_voice_gain` |
| `route.rs` | `default_output`, `default_output_id`, `default_output_is_bluetooth`: the default output read without opening it |
| `stretch.rs` | WSOLA speed change with pitch kept (`MIN_PERCENT` 80, `MAX_PERCENT` 160) |
| `voice.rs` | `StreamingVoice`, `stream_sentence`, `stream_line`, `PLAYBACK_RATE` 44,100 Hz |
| `pokka.rs`, `pokka_gate.rs` | Pokka synthesis and availability checks |
| `phonon.rs`, `phonon/voices.json` | Phonon S in process |
| `gpu_recovery.rs`, `gpu_recovery_core.rs` | GPU fault handling shared with `decide` and `speakers` |
| `coverage.rs` | the word check: alignment with protected meaning and repeated-phrase rejection |
| `drama3.rs`, `memory_line.rs`, `compute_flag.rs` | the personal edition's own voice engine client and its memory and compute coordination |
| `scripts/` | `fetch_phonon.py`, `phonon.lock.json` |

The public bundle includes Phonon S with Edwin only. Pokka Mini (the default selection in Setup) and Pokka Full are optional downloads ([editions.md](../../docs/editions.md)).

Both editions read a saved Supertonic choice as Phonon S with Edwin.

## Speech queue and playback

- `SpeechQueue::new(tts, CoreAudioOutput)` owns a sleeping worker and a 32-job channel. `speak(text, "en"|"pl")`
  returns the job ID at once; results and errors arrive on `events`.
- `interrupt()` (barge-in, Speaking off) advances the cancellation epoch, drops queued jobs, checks cancellation
  between denoising steps and stops playback. A native ONNX call in progress finishes, but its result is not played.
- Normal completion keeps the device open until the last sample has passed the speaker: device latency plus a 20 ms
  tail (`TAIL_SECONDS`).
- Speaking flag (`set_speaking_hook`): one count across every queue; on at the first sample, off 150 ms
  (`SPEAKING_LINGER`) after the last sample of the last queued job or at once on `interrupt()`; released after 1.5 s
  (`SPEAKING_SILENCE_CAP`) while a job waits for its first sample.
- `SpeechPacket::Sentence` marks where a sentence's audio starts; playback reports it through `set_spoken_text_hook`
  when the speaker reaches it, and loudness every 30 ms (`LEVEL_PERIOD`) through `set_level_hook`.
- Streaming first sentence: `Prebuffer` estimates the played length from the text (15 characters per second divided
  by the pace the queue passes as `Synthesizer::pace`) and the generation rate, and starts with
  `length × (1 − rate)` buffered, ×1.15 + 0.12 s, at most 1.2 s (`PREBUFFER_CAP`).
- Underrun inside a sentence: fade out over 5 ms, wait for 0.35 s of audio (`REBUFFER_SECONDS`) or the next sentence,
  fade in, log one `voice: playback underrun` line (at most one per 10 s) and lower the remembered rate.
- Nothing to play for 2 s (`IDLE_RELEASE`) closes the device until audio arrives, so a stalled reply never holds
  Bluetooth headphones. Logged: `voice: output is now <device> (<transport>, <rate>, <channels>)` on a route change,
  CoreAudio's text on a stream error, no first audio after 10 s, a gap of 5 s or more, and a reply that played nothing.

## Output recovery mid-reply

1. A 4 s stall (`OUTPUT_STALL`), a stream error, or a new default output held for 250 ms (polled every 100 ms) closes
   the stream.
2. Playback reopens on the current default and replays from the start of the sentence that had reached the speaker
   (the cursor keeps at least the last 3 sentences and any unfinished, up to 32).
3. At most two reopens per reply (`MAX_REOPENS`); a third loss fails the reply.
4. Each recovery logs `voice: output moved to <device> mid-reply; resumed from sentence N`.

The device seam (`Outputs`, `OutputStream`, `Render`) lets tests drive a fake device through the same render code.
Replies never put Bluetooth headsets into call mode: playback is a plain output stream, and `tests/no_call_mode.rs`
fails if any speak source opens an input or a voice-processing unit.

## Phonon S and streaming voices

- `speak::phonon` runs Phonon S (`gradium/phonon-31m-en`, Apache-2.0) in process on the CPU through the pinned `ptts`
  git crate (rev `49b9033`, built without `hub`, so it never downloads), using Edwin from
  `gradium/phonon-voices`. `phonon/voices.json` lists the wider upstream catalogue.
- `models/phonon-31m-en` is filled by `crates/speak/scripts/fetch_phonon.py` from the local Hugging Face cache, pinned
  in `crates/speak/scripts/phonon.lock.json` and bundled by `scripts/bundle_models.py`.
- `StreamingVoice` is implemented by Phonon S and Pokka here and by ElevenLabs and the own-engine voice in
  `crates/app/src/speech_voice.rs`. `stream_sentence` and `stream_line` add sentence labels for the island, resample to
  44.1 kHz and apply the same WSOLA stretch.
- Voice speed is applied after synthesis by `stretch`; stored bank lines are kept at natural speed and stretched on
  playback. The setting and its default: [settings.md](../../docs/settings.md).

## Quoted voices (personal edition)

The personal edition's own voice can say a quoted span in another reference voice. Compiled out of the public edition
(the `speak/public` feature, `scripts/check_public_split.py`); details, the store's voices and how a voice is made:
`docs/personal/quoted-voices.md`.

The interface, for the agent and for any caller (a persona mode included): the speak text itself. A span wrapped in
`<voice name="NAME" mood="MOOD">…</voice>` is said with that voice's reference; `mood` is optional. Nothing else is
needed: queue the text as usual (`SpeechQueue::speak`, the `speak` tool), one tag per span, as many spans as you like.

```text
As he put it. <voice name="someone" mood="intense">Stand up straight. [pause] Do it now.</voice> Then I went on.
```

- A span is its own sentences: text before it and its last words are closed with a full stop when they are not
  (`quoted_voices::voice_breaks`). Write whole sentences inside.
- Drama 3's delivery tags (`[laughs]`, `[sighs]`, `[pause]`, `<whisper>` …) work inside a span.
- Names and moods are matched as slugs (`Jane Doe` finds `doe`; the last word of a name finds a folder).
  An unknown mood is the voice's `calm`, else its first mood. An unknown name, a voice without a current codes cache,
  or the Python worker (which has no voices) says the span in the usual voice; each problem is logged once per run
  (`voice_unknown`, `voice_no_codes`, `voice_mood_missing`).
- The island, the phone, the journal and every lighter voice see the plain words: the tags never show and are never
  read out. The word check runs on each sentence as always. The voice bank and acks (`Service::render`) stay in the
  usual voice: their voice tags are dropped.
- `Service::set_voice_store(<data>/voices)` (the app sets it) and `Service::voice_summary()` (the list the `speak`
  tool shows; `agent::quoted_voices` reads the same store for the tool description).
- Store layout: `<data>/voices/<name>/<mood>.wav` (10-30 s, one clean speaker), `<mood>.txt` (its exact transcript),
  `<mood>.codes.safetensors` (codec codes, made by `drama3/encode_reference.py` with the Drama runtime's Python;
  stamped with the SHA-256 of the wav and txt, so an edited clip is never used with stale codes).
- Engine: the request's `voices` list (per sentence: null or `{key, transcript, codes}`) makes the Rust worker swap its
  reference and cached system prefix before that sentence (`Engine::set_voice`, `drama-engine` `jarvis.rs`); a batch
  never mixes voices; the usual reference is back after every request, except a request wholly in one voice (a
  persona's answer, stretch by stretch): the client marks it `hold` with that voice's other moods in `prepare`, the
  worker keeps the voice after it and builds the other moods' prefixes while it plays, and the next request in another
  voice swaps back first (23 Nov). Each swap is a `voice` event with `swap_ms` (`prepared: true` for the ahead ones).
- The queue (`SpeechQueue`) starts a job's synthesis as soon as the job before it is synthesized, while that one still
  plays, so a reply queued in stretches has no gap at the joins (`the_next_job_is_synthesized_while_the_last_one_plays`).
- Checks: `cargo test -p speak --lib -- quoted voice_tag`, the `drama-engine` test `serve_voices`, and
  `crates/drama-engine/examples/drama-voice-swap.rs` (opt-in, loads the model) for swap latency and offline takes.

## GPU failure recovery

- Every command buffer is checked before readback; a failure returns `gpu_recovery::GpuError`, and ORT's string
  boundary keeps a fault receipt so finite output cannot hide a failed custom operator.

## Tests

- `cargo test -p speak` (fast, no model). `tests/word_check_takes.rs` replays logged word-check rejections when its
  lab file is present and skips otherwise.
- Opt-in Phonon S test with local assets only — `cargo test -p speak phonon_synthesizes -- --ignored`.
- Offline output without a device uses `WavOutput::new(path)`.

## See also

- [voices.md](../../docs/voices.md): the voice picker
- [settings.md](../../docs/settings.md): voice speed and the Speaking settings
- [resilience.md](../../docs/resilience.md): failures and logs
- [models.md](../../docs/models.md): model downloads
