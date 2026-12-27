# Third-party notices

Scope: the Heimdall Alpha public edition, as built from `scripts/bundle_models.py` (public), the speakers, listen, decide, speak, night and archive crates, and the agent runtime. The personal-only pieces are listed at the end and are not in the public build.

Full licence texts are in `licenses/`. The root `LICENSE` is Apache-2.0. `NOTICE` carries the attribution text and the Apache-2.0 NOTICE files.

Obligation keys: **attribution** (credit in NOTICE), **notice kept** (copyright notice must ship), **licence copy** (licence text must ship), **terms** (use restriction or condition on the weights).

## Bundled engines and runtimes

- **Node.js 26.8.1**. Licence: Node.js licence (MIT-style, with bundled-dependency notices). Text: `licenses/Node.js-LICENSE.txt`. Obligation: licence copy.
- **Pi agent packages 1.4.0**: `@earendil-works/pi-coding-agent`, `pi-agent-core`, `pi-ai`, `pi-codemode`, `pi-mcp`, `pi-telemetry`, `pi-tui`. Licence: MIT, Copyright (c) 2025 Mario Zechner. Text: `licenses/Pi-MIT.txt`. Obligation: licence copy, notice kept.
- **Splash native inference engine 1.4.1** (`splash` engine binary and `splash.metallib`, from `incoai/splash`). Licence: Apache-2.0. Text: `licenses/Apache-2.0.txt`; the Splash LICENSE is byte-identical. Notices: `licenses/Splash-THIRD_PARTY_NOTICES.txt` (llama.cpp/ggml among them). Obligation: licence copy, notice kept. Bundled in `Contents/Resources/splash/engine`; Splash's Python server is not shipped (Heimdall's Rust `heimdall-splash` replaces it), so none of its Python, Tcl or Tk components ship.
- **ONNX Runtime** (statically linked through `ort` 2.0.0-rc.13). Licence: MIT, Copyright (c) Microsoft Corporation. Text: `licenses/ONNX-Runtime-MIT.txt`. Version not verified. Obligation: notice kept.
- **ort** 2.0.0-rc.13 and ort-sys. Licence: MIT OR Apache-2.0. Texts: `licenses/Apache-2.0.txt` and `licenses/ONNX-Runtime-MIT.txt`. Obligation: licence copy for the chosen option.
- **llama.cpp and ggml** (the ggml CPU and Metal backends in `crates/speakers/vendor/ggml`). Licence: MIT, Copyright (c) 2023-2026 The ggml authors. Text: `licenses/llama.cpp-ggml-MIT.txt`. Obligation: notice kept.
- **NeMo-Speech.cpp** (diarization code, `crates/speakers/vendor/nemo-speech`). Licence: Apache-2.0, Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. Texts: `licenses/NeMo-Speech-NVIDIA-Apache-2.0.txt`, and its NOTICE in `NOTICE`. Obligation: licence copy, NOTICE kept.
- **mlx-swift 0.33.0** (native embedding worker, `crates/archive/embedding/native`). Licence: MIT, Copyright (c) 2023 ml-explore. Text: `licenses/MLX-Swift-MIT.txt`. Obligation: notice kept.
- **mlx** (C++ core built by mlx-swift). Licence: MIT, Copyright (c) 2023 Apple Inc. Text: `licenses/MLX-MIT.txt`. Version inside 0.33.0 not verified.
- **Decider V13 runtime (`libd1v13_engine.dylib`, `libmmbert_nax.dylib`, `mmbert_nax.metallib`)** (`crates/decide/engine-v5/nax`, Rust/Metal runtime with `tokenizers`, `serde`, `safetensors`, `objc2-metal`). Licences: MIT OR Apache-2.0 (`licenses/Apache-2.0.txt`). Legacy `libd1v5_engine.dylib` / `mlx-rs` is no longer shipped in 0.2.3 public builds.
- **mlx-swift-lm** at `c53d7d48`. Licence: MIT, Copyright (c) 2024 ml-explore. Text: `licenses/MLX-Swift-LM-MIT.txt`. Obligation: notice kept.
- **Other Swift packages resolved by the embedding worker** (`crates/archive/embedding/native/Package.resolved`). swift-transformers 150169bf and swift-jinja 2.5.1: Apache-2.0 (`licenses/Apache-2.0.txt`). swift-crypto 4.5.2 and swift-asn1 1.7.3: Apache-2.0, NOTICE files reproduced in `NOTICE` (`licenses/swift-asn1-LICENSE.txt`). swift-collections 1.7.3, swift-numerics 1.1.1, swift-syntax 603.0.2: Apache-2.0 with Runtime Library Exception (`licenses/Swift-Apache-2.0-runtime-exception.txt`). yyjson 0.12.0: MIT (`licenses/yyjson-MIT.txt`). Whether each is linked into the shipped worker was not verified.
- **ptts 0.4.1** (`xn-ptts` rev `49b9033e`, linked into `speak`). Licence: MIT OR Apache-2.0. Texts: `licenses/ptts-MIT.txt` and `licenses/Apache-2.0.txt`. Obligation: licence copy for the chosen option.
- **pokka-core 1.0.2** (`bgub/pokka`, vendored in `crates/pokka-core`, linked into `speak`, with Apple Silicon M5 Metal 4 NAX and M1–M4 Metal Q8 precompiled `.metallib` shaders). Licence: Apache-2.0. Text: `licenses/Apache-2.0.txt`. Obligation: licence copy, attribution (`licenses/Pokka-ATTRIBUTION.md`).
- **flexaudio** (vendored, `crates/capture/vendor/flexaudio`). Licence: MIT, Copyright (c) 2026 tubome / Studio Sadola. Text: `licenses/flexaudio-MIT.txt`; upstream notes in `crates/capture/vendor/flexaudio/NOTICE.md`. Obligation: notice kept.
- **Vella Metal kernels** (`crates/listen/src/metal/vella_formats27.metal`; adapted tiles in `crates/decide/src/whisper.metal`, `crates/speak/src/pointwise.metal`, `crates/speakers/src/kernels.metal`, each crate with its `VELLA-LICENSE`; `crates/decide` is MIT-licensed for it). Licence: MIT, Copyright (c) 2026 Vella contributors. Text: `licenses/Vella-MIT.txt`. Obligation: notice kept.
- **cfg_aliases 0.2.2** (build-time crate, Rust registry). Licence: MIT. Its notice file is `licenses/cfg_aliases-NOTICES.txt`. Obligation: notice kept.

## Models

The public app includes stock Silero, Smart Turn and Phonon S with Edwin. The remaining speech models download in Setup. EmbeddingGemma is optional. See NOTICE and the two resource manifests for delivery and file hashes.

- **Parakeet ASR weights**: `FluidInference/parakeet-ultra-coreml` at `95eaa59a39d4394f047a4dc5cce480388a60d1b6`, a Core ML conversion of `moondream/parakeet-ultra`, a post-train of `nvidia/parakeet-tdt-0.6b-v3`. Licence: CC-BY-4.0. Text: `licenses/CC-BY-4.0.txt`. Credit: Parakeet Ultra by Moondream; parent by NVIDIA; Core ML conversion by FluidInference. Obligation: **attribution**. The conversion uses an int8 encoder and fp16 decoder/joint; the files are used as published. We did not confirm that the weights are unchanged in content, so that phrase is not used.
- **Silero VAD** (`silero_vad.onnx`, `snakers4/silero-vad` at `1e261b03`). Licence: MIT, Copyright (c) 2020-present Silero Team. Text: `licenses/Silero-VAD-MIT.txt`. Obligation: notice kept.
- **Smart Turn v3.2 CPU** (`pipecat-ai/smart-turn-v3` at `f766f81d`, stock model; the personal `toby-turn` variant is excluded from the public build). Licence: BSD-2-Clause, Copyright (c) 2024-2025 Daily. Texts: `licenses/SmartTurn-BSD-2-Clause.txt` and `licenses/Whisper-MIT.txt` (Whisper Tiny encoder, Copyright (c) 2022 OpenAI). Obligation: notice kept.
- **Phonon 31m English** (`gradium/phonon-31m-en` at `541f5752`) and **Edwin** (`gradium/phonon-voices` at `da6c9ec0`, identical to Apache-2.0 revision `48cc4f31`, filtered catalogue in Heimdall, see `licenses/Phonon-NOTICE.md`), by Gradium. Licence: Apache-2.0. Text: `licenses/Apache-2.0.txt`. Obligation: licence copy. The model card's responsible-use section (no impersonation, no cloning without consent) is a use term, not a licence condition.
- **Pokka 1.0 TTS (`Pokka Mini` 15 languages / 30 voices, `Pokka Full` 25 languages / 40 voices)** (`bgub/pokka`). Licence: Apache-2.0 (`licenses/Apache-2.0.txt`). Includes **Kyutai Mimi** (`kyutai/mimi`, CC-BY-4.0, `licenses/CC-BY-4.0.txt`) audio codec latents and 40 permissive studio voice presets (`CC0-1.0`, `CC-BY-4.0`, `Apache-2.0`). Full voice-preset attributions (`voices/ATTRIBUTION.md`) in `licenses/Pokka-ATTRIBUTION.md`. Obligation: **attribution** and **licence copy**.
- **Muse Glimmer 1.5** (`meta-models/Muse-Glimmer-1.5-30B-GGUF`, recommended optional local model run via Inco Splash or any OpenAI-compatible local engine; never bundled in the Heimdall app). Subject to its upstream model licence and terms; downloaded separately by the user.
- **Decider V13 fine-tune** (`Toby-NoSkillSon/heimdall-decider-v13`, downloaded on first run via `model_downloads.lock.json`). Base model: `jhu-clsp/mmBERT-base` (ModernBERT), Licence: MIT. Replaces the legacy LiquidAI d1-2B (LFM Open License v1.0) decider weights in 0.2.3 public builds.
- **ReDimNet2-B6 speaker embedding** (`speakers/ReDimNet2B6.onnx`, from `soniqo/ReDimNet2-B6-ONNX-FP32`, upstream `PalabraAI/ReDimNet2`). Licence: MIT, Copyright (c) 2026 Palabra.ai. Text: `licenses/ReDimNet-MIT.txt`. Obligation: notice kept.
- **Nemotron 3 Diarization** (`speakers/Nemotron-3-Diarization.q8_0.gguf`, `nvidia/Nemotron-3-Diarization` at `f667ed73`). Licence: OpenMDW-1.1, copyright NVIDIA. Text: `licenses/OpenMDW-1.1.txt`, read from https://openmdw.ai/license/1-1/. Obligation: **licence copy** (the full agreement) and **notice kept**. The OpenMDW terms impose no use, field, revenue or output restriction.
- **MossFormer2 speech separation** (`night/model.int8.onnx`, `ipsilondev/MossFormer2-SS-16K-ONNX` at `abd8b126`; upstream `alibabasglab/MossFormer2_SS_16K`). Licence: Apache-2.0 for the ONNX export; MIT for the upstream code. Texts: `licenses/Apache-2.0.txt`, `licenses/MossFormer2-MIT.txt`. Obligation: licence copy, notice kept.
- **EmbeddingGemma 2** (`google/embeddinggemma-2` at `914f7f89`, memory-search embedding). Licence: Apache-2.0 (model card label; the Gemma 4 licence page states Apache License 2.0). Text: `licenses/EmbeddingGemma-Apache-2.0.txt`. Obligation: licence copy. The card says deployments must adhere to the Gemma Prohibited Use Policy: https://ai.google.dev/gemma/prohibited_use_policy (URL resolves, checked 2026-10-27).
- **Qwen3.8 27B UD-Q4_K_M GGUF** (`unsloth/Qwen3.8-27B-GGUF`, quantised from `Qwen/Qwen3.8-27B`). Licence: Apache-2.0, Copyright 2026 Alibaba Cloud. Text: `licenses/Qwen3.8-Apache-2.0.txt`. Heimdall downloads this model through Splash; it is not bundled. Obligation: show the licence and copyright in the download flow.

## Vendored source

- `crates/speakers/vendor/nemo-speech`: NVIDIA, Apache-2.0. Its own `NOTICE` and `THIRD_PARTY_NOTICES.md` are in that directory. The THIRD_PARTY file lists KenLM (LGPL), Open JTalk, CppJieba, SentencePiece, OpenFST, RE2, protobuf and CUDA. The speakers CMake build compiles only `src/asr/features`, `encoder`, `diar`, `common` and `runtime/ggml`, so those listed components are not in this build. That is from the CMake globs, not a release-build check. For parakeet.cpp see `licenses/parakeet.cpp-MIT.txt` (Copyright (c) 2025 Jason Ni).
- `crates/speakers/vendor/ggml`: MIT (see above).
- `crates/speakers/vendor/FluidAudio-LICENSE`: Apache-2.0, adapted algorithm (`licenses/FluidAudio-Apache-2.0.txt`). No FluidAudio code is shipped.
- `crates/speakers/vendor/ReDimNet-LICENSE`: MIT (see above).
- `crates/night/third-party`: MossFormer2 licences (see above).
- `crates/speak/phonon/NOTICE.md`: Heimdall's own notice for Phonon (Apache-2.0).
- `crates/pokka-core`: Pokka 1.0 TTS Rust/Metal runtime (`bgub/pokka`, Apache-2.0). See `licenses/Pokka-ATTRIBUTION.md` for Kyutai Mimi (`CC-BY-4.0`) and studio voice preset credits.

## Rust and npm packages

[Package notices](licenses/Package-NOTICES.txt) lists each third-party Rust package by name and version and each npm installation path, including nested copies. Look up the bracketed identifiers in the full texts below the index. The app carries the same file in `Contents/Resources/licenses/`.

The inventory covers the workspace, both Decider Cargo lockfiles and the agent runtime’s npm lockfile. It includes build tools, other platforms and optional components such as the legacy Pi runtime. A listing does not establish that a package is linked into a particular build.

To refresh after a dependency change, run `python3 -I scripts/package_notices.py --write` with Python 3.11 or later. The generator verifies each registry archive against its lockfile checksum before reading it. It uses local caches first. Add `--offline` to forbid downloads. Review `licenses/package_notice_sources.json` for packages whose archives omit licence texts. Where a package offers Apache-2.0 and omits the licence file, the inventory supplies the Apache text. For MIT packages without an upstream copyright line, the inventory identifies the project or author separately from the standard terms.

Run `python3 -I scripts/package_notices.py` to check the committed file offline. The public bundle step also verifies the installed copy against the source.

## Not in the public build

- Drama 3 model and runtime, and Supertonic 3 assets: personal edition only (`scripts/bundle_models.py`, `scripts/check_public_bundle.py`).
- Smart Turn `toby-turn` variant: personal only.
- iroh peer-to-peer stack (`friends` crate): personal only.
- Xiph libopus (`crates/speakers/vendor/opus`, BSD-style): linked as a static library in the speakers CMake target, but `heimdall_nemo` has no undefined references to it, so no Opus code is pulled into the binary. Checked with `nm` on the existing debug build of `libheimdall_nemo.a`, not on a release build.
- Sortformer v2.1 Core ML weights (CC-BY-4.0, FluidInference) and Pyannote Community-1 QA export (CC-BY-4.0): QA only, not bundled.
- TCL intelligent_wakeup checkpoints: not wired in shipped source.

## Not a licence component

- **Wake cue**: the app plays macOS's system sound `Tink` by name (`NSSound.soundNamed`, `crates/app/src/bridge/speech_policy.rs`). No audio file is shipped and none appears in git history. Apple's system sound terms are not read.
- **Third-party app & provider trademarks and icons** (`crates/ui/assets/providers/` and installed app icons read via `NSWorkspace::iconForFile`): Anthropic (Claude / Claude Code), OpenAI (ChatGPT / Codex), OpenCode (Anomaly), xAI (Grok), Google (Gemini, Antigravity), Meta (Muse / Muse Glimmer), T3 Code (unofficial companion; installed locally by user, never bundled), Inco (Splash), Homebrew, Arsenal, and Vella. All third-party product names, logos, and trademarks are the property of their respective owners and are used solely for nominative identification of compatible tools and integrations. Source origins and brand-term audit notes are tracked in `crates/ui/assets/providers/SOURCES.md`.

## Open items

- **Decider V13 training data provenance**: verify whether `Toby-NoSkillSon/heimdall-decider-v13` weights include any personal archived speech, Discord call participants, or third-party-labelled data before public redistribution.
- **Unverified**: ONNX Runtime version; mlx C++ version inside mlx-swift 0.33.0; which Swift packages are linked into the worker; the full Node.js bundled-dependency texts beyond what is in `licenses/`.
