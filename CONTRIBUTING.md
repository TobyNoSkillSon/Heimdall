# Contributing to Heimdall

Fork, build, check, send a pull request. The deeper rules for code, tests and docs are in
[docs/contributing.md](docs/contributing.md).

## Build from source

### What you need

- A Mac with Apple silicon and macOS 14.4 or later; macOS 26 recommended. About 6 GB of disk for the models and 25 GB
  for the Rust build.
- **Xcode 27.2**, selected with `xcode-select`. The Command Line Tools alone are not enough: the Metal shaders need
  Xcode's `xcrun metal`, and the speakers crate refuses any other Apple clang than the one pinned in
  `crates/speakers/native/build-lock.json` (today `clang-2100.4.1.1`, from Xcode 27.2).
- Rust, stable, from [rustup](https://rustup.rs).
- From [Homebrew](https://brew.sh): CMake, Python 3.11 or later (build scripts only; nothing Python ships in the app)
  and ffmpeg.
- [cargo-nextest](https://nexte.st), for `scripts/check.sh`.

No certificate, Apple Developer account or anything of the developer's is needed. The public edition is the default
build: its own app ID (`com.tobynoskillson.heimdall`), its own data folder (`<home>/.heimdall`) and its own Keychain
names, and it starts blank.

### Once per Mac

```sh
sudo xcode-select -s /Applications/Xcode.app/Contents/Developer
sudo xcodebuild -license accept
xcodebuild -downloadComponent MetalToolchain        # about 840 MB
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
brew install cmake python ffmpeg
curl -LsSf https://get.nexte.st/latest/mac | tar zxf - -C "$HOME/.cargo/bin"
```

### Build the app

```sh
git clone https://github.com/<you>/Heimdall.git && cd Heimdall
scripts/fetch_models.sh                 # pinned models into models/, each checked against its SHA-256
scripts/build_decider_v5.sh --lock      # the decider's MLX engine; rewrites its lock for this Mac
git commit -am "Locks for this build"   # bundle.sh builds only committed sources; keep this commit out of pull requests
scripts/bundle.sh --adhoc               # dist/public/Heimdall Alpha.app, ad-hoc signed
```

`fetch_models.sh` brings the models only. The speaker tests' meeting recording comes separately, when you want those
tests: `python3 crates/speakers/scripts/fetch_models.py --test-data`.

Run the app from Applications: only a copy there may use the login Keychain. Started from `dist/`, it offers to move
itself there. Each ad-hoc rebuild has a new signature, so macOS asks again for the microphone, screen and
accessibility, and a key an earlier build saved may have to be entered again. With a free Apple Development certificate (Xcode → Settings →
Accounts), `git config heimdall.signingIdentity <SHA-1>` and plain `scripts/bundle.sh` keep the grants across rebuilds.
Details: [docs/install.md](docs/install.md).

## Check a change

No models, certificate or app install needed:

```sh
cargo test -p <crate>          # while you work
scripts/check.sh --change      # before you push: every crate your change can reach, against main
scripts/check.sh --tests       # after a large change: the whole suite and the public-edition gates
```

The last line says `CHECK PASSED` or `CHECK FAILED`, with each failed step's log above it. Plain `cargo build` and
`cargo test` build the public edition. Tests never load a model, open the microphone or touch your real data;
model tests are `#[ignore]`d.

CI runs on every pull request: a macOS runner with Xcode 27.2 runs `scripts/check.sh --tests`, with no secrets and no
model downloads ([.github/workflows/ci.yml](.github/workflows/ci.yml)). A first pull request waits for a maintainer to
approve the run.

## Send a pull request

1. Fork the repository and branch from `main`: `git checkout -b fix/short-name`.
2. Keep one change per pull request. A fixed bug leaves a test behind. Docs ship inside the app, so change the page
   that describes what you changed in the same pull request.
3. Run `scripts/check.sh --change` and push to your fork.
4. Open the pull request against `main` and fill in the template.

Never commit model weights, recordings, screenshots of someone's screen, or keys. Code goes in `crates/`, the build in
`scripts/`, the agent's skills in `skills/`, the design notes in `docs/`; each crate has its own README and
`ARCHITECTURE.md` maps them.

By sending a pull request you agree that your contribution is licensed under Apache-2.0, as section 5 of `LICENSE`
says.
