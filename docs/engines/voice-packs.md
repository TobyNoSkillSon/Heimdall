# Install a voice package

A fresh public install speaks with Edwin from Gradium’s [Phonon S 31M English](https://huggingface.co/gradium/phonon-31m-en) using the Q8 model and [Edwin embedding](https://huggingface.co/gradium/phonon-voices). The built-in runtime is [ptts](https://github.com/gradium-ai/xn-ptts). Selecting **Current setting** in the Mac speech engine picker restores the saved voice.

## Try the offline template

Use the existing data directory for the intended edition, outside the application bundle. Set DATA to that absolute path. Run these commands from the source root with Python 3.9 or later.

```sh
python3 scripts/voice_pack.py inspect docs/engines/voice-template
python3 scripts/voice_pack.py install docs/engines/voice-template --root "$DATA"
```

Refresh the Mac engine list. In Speech select **Wave test** (`pkg:example.wave`). Review its code and content pin before local approval. Preview Low and High. This fixture plays tones so the complete launch and switching path can be checked without weights. Installation never executes, selects or approves the package.

## Build a package

Copy [voice-template](voice-template/) to a working folder. Assign one stable lowercase ID per exact model variant. Keep that ID across runtime updates. Give a different variant a new ID. Declare only one executable, one model, all data files and every supported stock speaker. One model may have multiple weight shards. Keep the executable self-contained and executable by the owner. Use a single native executable with linked runtime or a system-interpreter script with its own implementation. Never import code from data files. Resolve data from the package working directory because the host stages the executable elsewhere.

- In [manifest.json](voice-template/manifest.json) keep speech schema and protocol 1. Set title, executable, assets and defaults. Include voice.json as an asset.
- In [voice.json](voice-template/voice.json) set model, version, kind, speakers, cloning and files. List the exact model and runtime revision. Use short labels with letters, digits, spaces or `._()-`, up to 64 UTF-8 bytes. Include the lowercase SHA-256 of every payload including the executable. Exclude the two metadata files. Recompute with `shasum -a 256` after edits. Compare against an independently trusted release before installing. Internal hashes alone cannot establish provenance.
- Implement [speech v1](speech.md) over NDJSON. Use the requested voice.preset, then hello defaults.speaker, then the first speaker. Return one terminal result or error per request. Stop on cancellation and EOF. Keep stdout for protocol messages. Keep raw text and credentials out of diagnostics.
- Leave recordings, private codes, credentials, caches and generated outputs outside the package. Preserve each original encoded response byte for byte or native samples at full precision, rate and channel order in private storage. Send only a separate playback derivative over v1 when conversion is needed. A v1 preview cache cannot reconstruct an original.

For **local**, include the model data, tokenizer and required phonemizer data. Never fetch dependencies at launch. For **remote**, package the client runtime and pin one model on a user-controlled server. For **service**, package the client for one hosted model such as an ElevenLabs model. Use authenticated HTTPS outside loopback, bounded requests and a local credential broker. Obtain permission for the destination and text before sending. The host clears inherited environment variables. No vendor client, token or upload is included here.

## Settings and recovery

Set package-specific options in the existing data directory’s `engines-overrides.json`. Merge the following entry while retaining other packages. Refresh and reselect to start with new defaults. An explicit stock selection takes precedence.

```json
{"example.wave":{"speaker":"High"}}
```

Switch Speech to **Current setting** before changing a selected package. Install an update from its new directory using the same ID. The installer verifies the complete copy before exchanging directories. Refresh and review changed content before selecting it. To revert an update, remove a package from discovery or restore a removal, use the corresponding command and refresh after each operation.

```sh
python3 scripts/voice_pack.py rollback example.wave --root "$DATA"
python3 scripts/voice_pack.py remove example.wave --root "$DATA"
python3 scripts/voice_pack.py rollback example.wave --root "$DATA"
```

Rollback swaps with the latest saved revision. Repeating it toggles those two revisions. Removal moves the directory out of engines into voice-history under that ID. It retains the bytes, settings and existing trust records. History consumes disk until explicitly cleared. The tool never purges weights. When a runtime fails, switch to Current setting before trying an earlier revision.

Personal builds look first under `models/personal/drama3` and `models/personal/jarvis-mini`, then use the old per-model locations when the corresponding folder is absent. Put Mini’s interpreter in its own `runtime/bin/Mini Jarvis Engine`. Legacy personal installs can still share Drama’s interpreter. Public builds skip both trees. Keep private reference clips, codes, checkpoints and research outside public packages.

## Listening quality

Use one listening board, language and snapshot at a time. Sort measured Elo descending, preserving ties. Match the exact variant first. Never assign a model score to a speaker or infer a release from a family name.

On 20 December 2026 the [Artificial Analysis open-weight provider voice board](https://artificialanalysis.ai/text-to-speech/leaderboard/provider-voice/open-weights) gave Kokoro 82M v1.0 1060 Elo (95% interval 1050–1070, 5,799 votes across eight voices). This is a model reference. No individual speaker, local conversion or third-party package inherits it. Phonon 31M English does not establish S Q8 with Edwin, and Ming 3.0 does not establish Tiny. Pocket lacks an exact comparable result. Leave these entries unranked. Controlled voice comparisons measure a different task.

## Prepare a selected optional package

Start in the source root. Read [the lock](../../scripts/optional-voices.json) for the selected revision, speaker list and every required group. Use local files only. Run the relevant audit below with absolute roots. No command downloads a model.

```sh
python3 scripts/optional_voice.py kokoro-82m --root kokoro-82m="$KOKORO" --root asset-kokoro-english-g2p="$G2P" --root asset-kokoro-british-lexicon="$UK"
python3 scripts/optional_voice.py pocket-tts --root pocket-tts="$POCKET"
python3 scripts/optional_voice.py ming-tts-native --root ming-tts-native="$MING"
```

For Kokoro or Pocket, add `--check-conversion` only to audit matching local derivatives. Converted files cannot replace release files. Review each runtime, its original audio output and notices independently. With approved hashes already in the lock, add `--runtime "$RUNTIME" --notices "$NOTICES" --output "$NEW_DIRECTORY"` to the original audit. Missing approval blocks assembly. Inspect the result with voice_pack.py, then follow the installation and rollback steps above. Keep the existing selection if any check fails. Never derive approval from the supplied package itself.

For a custom agent implementation, start from the Wave template. Test two distinct speakers, missing files, offline errors, stop during playback and restoration of the previous choice. Remote and service packages must name the destination and request consent before sending text. Never send a sample through the local preview interface. Document the exact variant, runtime, license, source hashes and a reproducible rollback in the package handoff.
