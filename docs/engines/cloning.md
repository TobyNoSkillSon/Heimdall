# Clone a voice

Edwin and the Wave test template offer stock voices only. No optional package in this checkout has a verified Setup cloning adapter. A package’s cloning flag alone cannot authorize a recording or make its adapter compatible.

1. Confirm the speaker consents to this use, storage and any named remote destination. Use your own voice or one you have permission to reproduce. Keep the previous engine ID, speaker and version so you can switch back.
2. Check the exact adapter’s accepted file formats, duration and transcript requirements. Follow its recommended length. The [archived controlled listening study](../archive/research/voice-cloning.md#3-benchmarks) used 5–15 seconds when a full reference was unavailable. That range is a recording starting point only. Skip import when the adapter has no verified requirements.
3. Record one person in a quiet room, with natural pauses and no music or overlapping voices. Save the original privately. Make any trim, resample, mono mix or transcript as a separate derivative. Keep generated codes private too.
4. With a verified adapter, import the permitted reference and audition a new sentence before selecting the clone. Listen for missing words, changes in pronunciation and background sound. Cancel if the sample fails or if the destination changes. Keep the previous voice selected until the preview passes.
5. To undo, select the previous package and speaker or **Current setting** for the saved built-in choice. If an update changed the runtime, [roll it back](voice-packs.md#settings-and-recovery). Removing the package retains recordings and codes. Handle consent withdrawal and any provider-side copies separately.

The personal [Drama 3 profile](speech.md#drama3-builtin-manifest-externalized-jarvis-configuration) accepts existing private reference files. Keep them out of source control and distribution. That profile is unavailable in the public build.

## Local Setup preview contract

Setup can offer the preview only for an independently pinned runtime and matching package. No current optional runtime has that approval. [Kokoro](https://huggingface.co/hexgrad/Kokoro-82M/blob/main/VOICES.md) uses stock voices. For [Pocket](https://github.com/kyutai-labs/pocket-tts) and [Ming Tiny](https://huggingface.co/inclusionAI/Ming-3.0-tts-tiny), the staged helper accepts a dropped or chosen PCM WAV of 5–30 seconds and asks for consent. This is the helper’s input policy. Use a single clean speaker and supply the matching transcript for Ming.

Implement `--heimdall-preview-v1` separately from speech v1. Read one JSON request from stdin with v=1, model, weights_dir, op=speak, text, stream=false, reference and native_output. Pocket receives reference.path. Ming receives reference.path and reference.text. Omit stock presets. Write a complete native Float32 WAV to native_output, close it and exit successfully. No network, enrollment, logging of sample data or child processes. On cancellation stop immediately. Setup discards the private working copy after preview, leaves the original intact and never changes the active voice. A failed or timed-out audition must not switch voices.
