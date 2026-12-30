# Heimdall Engine Packages (v1)

Public 0.2.5 supports speech, transcription and decider packages. The schema also defines `gaze` and `gesture` for personal builds. Camera input is unavailable in the public app.

Heimdall discovers and hosts optional external engine packages and first-party built-in profiles on the Mac through the shared `heimdall-engines` crate (`crates/engines`, Rust import `heimdall_engines`).

Existing settings and built-in providers stay intact behind the reserved choice `legacy` (`"Current setting"`). Engine selections and trust approvals are persisted separately in `<data_root>/engines-state.json` and `<data_root>/engines-trust.json`. No existing settings are migrated and no assets or model weights are copied.

## Package Layout and Discovery

Packages are discovered only as direct child directories of `<data_root>/engines/` containing a `manifest.json`:

```text
<data_root>/
  engines/
    example.echo/
      manifest.json
      bin/engine
      weights/shard-0001.safetensors
  engines-state.json       # persisted selection per capability
  engines-trust.json       # local Mac trust pins for external executables
  engines-overrides.json   # optional local-only defaults overrides
  engines-run/             # private 0700 per-launch executable copies, removed when a session ends
```

Discovery (`init` and `refresh`) is strictly data-only:
- Never executes package binaries or scripts.
- Rejects symlinks anywhere at `<data_root>/engines`, package directories, `manifest.json`, `executable`, or `assets` (opened with `O_NOFOLLOW` and verified regular files).
- Rejects absolute paths, `..` / `.` traversal, backslashes, control characters, duplicate asset paths, and duplicate package `id`s (all colliding packages are excluded).
- Enforces metadata bounds (`manifest.json <= 64 KiB`, `defaults <= 64 KiB` and depth `<= 16`, up to `256` packages and `256` assets per package).

## Manifest Schema (v1)

External engine package:

```json
{
  "schema": 1,
  "id": "example.echo",
  "title": "Example Echo",
  "capability": "decider",
  "protocol": 1,
  "executable": "bin/engine",
  "assets": ["weights/shard-0001.safetensors"],
  "defaults": {}
}
```

First-party built-in profile (replaces `executable` with `builtin`):

```json
{
  "schema": 1,
  "id": "builtin.fast",
  "title": "Fast Built-in",
  "capability": "transcription",
  "protocol": 1,
  "builtin": "apple-fast",
  "assets": [],
  "defaults": {}
}
```

Rules:
- `schema`: must be `1`.
- `id`: 1–64 bytes of lowercase ASCII letters, digits, `.`, `-`, or `_`. Exposed on settings surfaces as `pkg:<id>`.
- `title`: single-line safe label (`<= 80` chars, no control characters).
- `capability`: one of `decider`, `speech`, `transcription`, `gaze`, `gesture`. One capability per manifest.
- `protocol`: must be `1` (required for external packages).
- `executable` vs `builtin`: mutually exclusive; exactly one must be set.
- `defaults`: JSON object (default `{}`). Local only — never sent over the settings wire. Optional local overrides in `<data_root>/engines-overrides.json` (keyed by manifest `id`) are recursively merged into `defaults` without modifying the package directory.

## Executable, Data-Only Assets, Local Pinning, and Invalidation

### Executable
- Must be a bounded regular file inside the package directory (`<= 512 MiB`), with no symlinks or traversal.
- Fully SHA-256 hashed during discovery and re-hashed before every launch.
- Must be non-empty and executable (`mode & 0o111 != 0` on Unix) before process spawn; launched directly without shell invocation.
- **The verified bytes are the bytes that run.** Every launch (local approval, approved remote selection, saved selection at startup) copies the executable through a no-follow descriptor into a fresh private directory `<data_root>/engines-run/<pid>-<n>/<package>/` (`0700`, exclusive `mkdirat` and `O_CREAT|O_EXCL|O_NOFOLLOW`), hashing while it copies. The copy (`0500`) is executed only if its SHA-256 equals the executable digest inside the validated content pin; a swap of the package file at any point after validation cannot change what runs. Assets and weights are never copied.
- The engine's working directory is its package directory, entered with `fchdir` on a handle opened without following symlinks, so package-relative data paths (`./weights/…`) keep working. `$0`, `__file__` and the executable's own directory point at the private copy, so engines must find their data through the working directory, not their own path.
- macOS download protection is kept, never removed or bypassed. A `com.apple.quarantine` mark on the package executable is read from the same descriptor the bytes are copied from, set on the private copy, and read back before launch. A copy whose mark is missing, different, empty, larger than 4 KiB or unreadable never runs. An unmarked executable gets no mark invented. A marked engine therefore meets Gatekeeper exactly as the downloaded file would.
- Cleanup never deletes recursively and never touches another live session. Every launch directory is named exactly `<pid>-<seq>` and holds an ownership marker (`heimdall-engine-launch`) naming that launch, the package folder and the executable. When a session ends, or at the next start for a launch whose process is gone, Heimdall works by no-follow descriptors. It unlinks only that generated executable (a regular file owned by this user) and the marker, and removes only folders that are then empty. Directories with another name, a missing or mismatched marker, another owner, or a live process stay, and so does any unrelated file, together with the marker that records ownership.
- Only the executable is pinned this way, so a package may not contain other code that could run. These fail closed before anything starts:
  - a symlink, device, FIFO or socket anywhere in the package;
  - any file other than the declared executable with an execute bit (a wrapper could `exec` it unverified);
  - a `#!` script whose interpreter or any path argument is relative, contains `..`, or lies inside `<data_root>`, or that passes `env` itself any option except `-S` or any `NAME=value` assignment (arguments after the command name belong to the command, so `#!/usr/bin/env -S python3 -u` is fine), or that gives `env` no command;
  - a Mach-O binary that loads libraries through `@executable_path` or `@loader_path`, from inside `<data_root>`, uses `@rpath` without a system search path, names a non-system dynamic linker, or sets dyld environment;
  - any other format (only `#!` scripts with a system interpreter and 64-bit Mach-O binaries are supported).
- Not covered: code a verified script reads and evaluates itself from the package at run time (for example `python3 -c "exec(open('helper.py').read())"`). Ship such engines as one file.

### Data-Only Assets (Including Large Model Shards)
- Declared `assets` are resolved in place inside the package directory; they are never copied or duplicated.
- Small assets (`<= 16 MiB`, `FULL_HASH_ASSET_THRESHOLD`) are fully SHA-256 hashed on discovery and before launch.
- Large data-only asset shards (`> 16 MiB`, up to `64 GiB` per shard and `256 GiB` per package) use **metadata-only checks** on discovery (`len`, `dev`, `ino`, `mtime` and `ctime` in seconds and nanoseconds, on an `O_NOFOLLOW` regular file) so catalog scans and `refresh()` never read gigabytes of model weights. `ctime` is set by the kernel on every write and cannot be put back by a user process, so a write anywhere in a shard, including bytes no sample window covers, changes the pin even when size and `mtime` are restored.
- Requests (`request(...)`) never hash or scan assets on disk.

### Local Pinning
- Only an explicit local approval on the Mac may grant execution trust for an external engine. The picker uses `select_checked(cap, option, approve_custom, expected_hash)`: the transaction proceeds only if the catalog entry and the package re-read from disk both have exactly `expected_hash`, the content hash the user was shown. A package rewritten (and even rescanned) to different content under the same id is neither launched nor trusted. Approval needs `expected_hash`; without `approve_custom`, a custom engine needs an existing valid pin for that content and never writes one. `legacy` always works; built-in profiles need no trust and are checked against `expected_hash` when given. Older callers of `select(cap, option, local = true)` trust whatever content is on disk at that moment.
- Trust is persisted to `<data_root>/engines-trust.json` **only after** package revalidation, a valid `hello`/`ready` handshake, and a second revalidation after the handshake all succeed. A package that changed while its process started is stopped, never published as active, and never pinned.
- Each trust pin binds:
  - `capability`
  - `content_hash` (SHA-256 over `manifest.json`, `executable`, full SHA-256 of all small assets, and regular-file identity metadata of all large shards)
  - `large_asset_samples` (O(1) bounded SHA-256 over head, middle, and tail `64 KiB` windows of every large asset shard — at most `192 KiB` read per shard regardless of total shard size).
- Remote/phone callers (`local = false`) and saved startup selections **never** grant trust and **never** launch unapproved packages. `options(cap, false)` lists only `legacy`, registered built-in profiles, and external packages matching a valid trust pin.

### Invalidation on Mutation
Any mutation to `manifest.json`, `executable`, any small asset, or any large asset shard (size, inode, `mtime` or `ctime` change, which covers any in-place write even outside the sampled windows and with `mtime` restored) invalidates the trust pin:
- `options(cap, false)` hides the package immediately after rescan.
- `select(cap, option, false)` refuses launch with a short safe error (`"engine package changed; re-approve on Mac"`) and spawns nothing.
- `refresh()` does **not** grant automatic trust; if the mutated or removed package is currently running, it is cancelled, stopped, and reverted to `legacy` (`state = "fallback"`).
- Startup restore (`init`) revalidates the trust pin before spawning; any mismatch, missing file, or tamper refuses execution and falls back to `legacy` (`state = "fallback"`).
- Re-approving a mutated package requires a fresh `refresh()` followed by an explicit local approval on the Mac (`select_checked(cap, option, true, Some(shown_hash))`).
- Limits: the large-shard pin detects change; it is not a cryptographic hash of unsampled bytes. Anything that resets `ctime` (root changing the system clock, restoring the shard from a backup in place) is outside it. Metadata-only changes such as a new extended attribute also move `ctime`, so they fail closed and need a fresh local approval. A data file swapped after the post-start check is read by the verified engine as data; it cannot change which code runs. A process running as the same user can still write into `engines-run/`; that user can already run code directly, so it is outside this boundary.

## Transactional Switching, Wrapper Transport, and Fallback

- External engines speak UTF-8 NDJSON v1 over private stdin/stdout (`crates/engines/src/transport.rs`), one process per active package, no shell invocation.
- Every frame has `v: 1`, `id` (string), `type`, and `data` (JSON object):
  - Handshake: host `hello` (with `capability`) -> engine `ready` (with matching `capability`).
  - Inference: host `request` -> zero or more engine `chunk` frames -> final `result` or `error`.
  - Cancellation: host `cancel` naming the request `id`.
- Switching is transactional:
  - During startup, `state(cap)` becomes `"switching"` while the previous provider remains published.
  - Only after revalidation, handshake, and atomic persistence succeed does the new engine replace the previous one.
  - Prior external sessions are marked cancelled and drained/dropped outside state locks; any late reply from a superseded generation is rejected.
  - Candidate failure keeps the last good provider active and grants no trust.
- Runtime failures and cancellation:
  - Caller cancellation (`cancelled() == true`) never triggers fallback.
  - Transport crashes, timeouts, protocol violations, or adapter calls to `invalidate(cap, reason)` tear down the external session and fall back to `legacy` with `state(cap) == "fallback"`.
  - Requests never retry after the first stream chunk is delivered, preventing duplicate playback.

## Settings Wire Integration

- Top-level settings snapshots advertise `engine_protocol: 1`.
- Per-capability choice items use IDs `engine.<capability>` with options from `options(cap, local)`, current effective value from `current(cap)`, and `engine_state` from `state(cap)` (`"ready"`, `"switching"`, or `"fallback"`).
- Refresh triggers via `POST /v1/settings` with `{"id":"engine.refresh","value":true}` and resends a fresh snapshot.
- Remote refusals return short safe messages only — never file paths, stderr, prompts, asset names, or defaults.

## Host Rust API (`heimdall_engines`)

- `Capability::{Decider, Speech, Transcription, Gaze, Gesture}` with `key(self) -> &'static str` and `from_key(&str) -> Option<Self>`.
- `init(data_root: &Path) -> Result<()>` (called once from `app` before adapter use).
- `refresh() -> Result<()>`.
- `options(cap, local) -> Vec<(String, String)>`, `current(cap) -> String`, `state(cap) -> &'static str`, `revision() -> u64`.
- `select(cap, option, local) -> Result<()>` (blocking; run off the main thread).
- `select_checked(cap, option, approve_custom, expected_hash: Option<&str>) -> Result<()>` (blocking; what the picker calls; see Local Pinning).
- `active(cap) -> bool` (`true` only for external engines).
- `request(cap, data, timeout, cancelled, chunk) -> Result<Value>`.
- `invalidate(cap, reason)`.
- `register_builtin(cap, id)` and `builtin(cap) -> Option<(String, Value)>`.
- Direct types exposed for host integration and isolated tests: `Catalog`, `Manifest`, `Engine`, `EngineKind`, `AssetEntry`, `AssetVerification`, `ScanLimits`, `Session`, and `EngineManager`.

## Per-Capability Adapter Specs

Adapter-specific request/chunk/result schemas, validation rules, and minimal fixtures are documented per capability:
- `docs/engines/decider.md`
- `docs/engines/speech.md`
- `docs/engines/transcription.md`
- `docs/engines/gaze.md`
- `docs/engines/gesture.md`
