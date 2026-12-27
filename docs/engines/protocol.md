# Heimdall external engine protocol (v1)

External engine packages run as local child processes communicating with Heimdall over private UTF-8 NDJSON stdin/stdout pipes. One process runs per active external package. No shell is ever invoked.

Read this when: you are writing, wrapping or debugging an external engine executable for Heimdall (`protocol: 1` in `manifest.json`). For package discovery, approval and built-in profiles see [README.md](README.md); for per-capability `data` fields see `docs/engines/<capability>.md`.

## Process launch and environment

Heimdall launches the package's `executable` path directly (`execve`, no arguments, no `/bin/sh`) after verifying it is a regular local executable file inside the package (not a symlink or directory).

- **Working directory:** the parent directory of `executable`.
- **Process group:** the child starts in its own process group (`pgid == pid`) so teardown reaches any child processes it spawns.
- **Standard streams:** `stdin` and `stdout` are private pipes reserved exclusively for v1 NDJSON frames. `stderr` is privately drained into a bounded 2 KiB diagnostic tail (never inherited and never sent raw to the phone). Never write logs or banner text to `stdout`.
- **Scrubbed environment:** Heimdall clears the entire inherited environment (`env_clear`) so host secrets (`HOME`, `USER`, `SSH_AUTH_SOCK`, API keys, tokens) are never passed. Only this minimal allowlist is set:

| Variable | Value |
| --- | --- |
| `PATH` | `/usr/bin:/bin` |
| `LC_ALL` | `C.UTF-8` |
| `LANG` | `C.UTF-8` |
| `TMPDIR` | `/tmp` |
| `NO_COLOR` | `1` |
| `HEIMDALL_ENGINE_PROTOCOL` | `1` |
| `HEIMDALL_ENGINE_CAPABILITY` | `decider`, `speech`, `transcription`, `gaze` or `gesture` |

## Wire framing

Every message in both directions is a single compact UTF-8 JSON object terminated by `\n` (a trailing `\r\n` is tolerated on read). Empty lines, invalid UTF-8, truncated lines at EOF, and non-object JSON values are protocol errors.

```json
{"v":1,"id":"req-1","type":"request","data":{}}
```

Required top-level fields (exact set of 4 keys; unknown top-level keys are rejected):

- `v` (integer): must be `1`.
- `id` (string): 1–64 ASCII bytes matching `[A-Za-z0-9._:-]`.
- `type` (string):
  - Host → Engine: `hello`, `request`, `cancel`
  - Engine → Host: `ready`, `chunk`, `result`, `error`
- `data` (object): JSON object (never `null`, array, string or primitive).

### Bounded limits

| Limit | Value |
| --- | --- |
| Max serialized frame size (excluding `\n`) | 4 MiB (`4,194,304` bytes) |
| Handshake timeout (`hello` → `ready`) | 5 s |
| Max `chunk` frames per request | 4,096 |
| Bounded inbound reader queue | 16 frames |
| Bounded outbound writer queue | 4 frames |
| Max stale frames drained per request after cancel | 64 frames |
| Max concurrently tracked unacknowledged cancelled IDs | 16 |
| Cancel frame write timeout | 50 ms |
| Retained `stderr` tail | 2 KiB |

Exceeding any wire bound, emitting malformed JSON, using the wrong `v`, or sending an unexpected or stale `id` terminates the session immediately so Heimdall can recover or fall back.

## Session lifecycle

### 1. Handshake (`hello` → `ready`)

Immediately after spawn, the host sends one `hello` frame with `id: "hello-1"`:

```json
{"v":1,"id":"hello-1","type":"hello","data":{"capability":"decider","defaults":{"prefix":"echo"}}}
```

The engine must reply within 5 s with `ready`, echoing the exact same `id` and matching `capability`:

```json
{"v":1,"id":"hello-1","type":"ready","data":{"capability":"decider"}}
```

If the engine returns `error`, mismatches `id` or `capability`, emits malformed output, exits or times out, the host kills the process group and rejects the engine.

### 2. Requests (`request` → `chunk`* → `result` | `error`)

Requests are issued sequentially with strictly monotonic IDs (`req-1`, `req-2`, …). Only the required capability inputs are sent in `data`:

```json
{"v":1,"id":"req-1","type":"request","data":{"task":"route","input":{"text":"hello"}}}
```

The engine emits zero or more `chunk` frames (each carrying the same `id` and an object `data`), followed by exactly one terminal frame with the same `id`:

- Success: `{"v":1,"id":"req-1","type":"result","data":{...}}`
- Request error: `{"v":1,"id":"req-1","type":"error","data":{"code":"invalid_input","message":"missing text"}}`

A well-formed `error` frame fails only that request and keeps the session open for subsequent requests. `code` and `message` are sanitized and truncated to bounded lengths.

### 3. Cancellation and stale IDs

When the host cancels an in-flight request (or a streaming `chunk` consumer aborts), it sends:

```json
{"v":1,"id":"req-1","type":"cancel","data":{}}
```

Engines should stop work for that `id` promptly and either emit a single terminal `error` frame (`{"code":"cancelled","message":"cancelled by host"}`) or stop replying for that `id`.

- **Cancelled IDs:** In-flight frames already queued for a cancelled `id` are drained and discarded by the host (never delivered to the next request), up to that ID's terminal `result`/`error` frame and within the stale-frame cap. Once its terminal frame is seen—or once a newer request completes—that ID is retired.
- **Late or mismatched IDs:** Any frame for an unknown ID, `hello-1`, an already-completed request ID, or a retired cancelled ID is rejected as a protocol error and immediately terminates the session.

### 4. Deadlines and blocked writers

The host enforces request deadlines and cancellation across both writing `stdin` and reading `stdout` using dedicated reader and writer threads. If an engine stops reading `stdin` and fills the OS pipe buffer, the host still breaks out at the deadline (or on cancel), sends `SIGKILL` to the child's process group (closing the pipe and unblocking the writer), reaps the child, and returns an error.

### 5. Shutdown

On clean session teardown (`Drop`):

1. The host closes `stdin` (EOF) and waits up to 50 ms for the child to exit cleanly.
2. If still running, the host sends `SIGTERM` to the child's process group and waits up to 150 ms.
3. If still running, the host sends `SIGKILL` to the child's process group and reaps the child.

On timeout, protocol violation, blocked-writer abort, or unrecoverable pipe failure, the host skips grace periods and immediately `SIGKILL`s the process group and reaps the child.

## Minimal working package fixture

A deterministic offline reference package (no model inference) lives at `lab/engines-v1/example.echo/`:

- Manifest: [lab/engines-v1/example.echo/manifest.json](../../lab/engines-v1/example.echo/manifest.json)
- Executable: [lab/engines-v1/example.echo/bin/engine](../../lab/engines-v1/example.echo/bin/engine)

Example wire transcript:

```json
{"v":1,"id":"hello-1","type":"hello","data":{"capability":"decider","defaults":{"prefix":"echo"}}}
{"v":1,"id":"hello-1","type":"ready","data":{"capability":"decider"}}
{"v":1,"id":"req-1","type":"request","data":{"op":"echo","task":"route","input":{"text":"hello"},"chunks":[{"step":1}]}}
{"v":1,"id":"req-1","type":"chunk","data":{"index":0,"value":{"step":1}}}
{"v":1,"id":"req-1","type":"result","data":{"ok":true,"capability":"decider","prefix":"echo","task":"route","input":{"text":"hello"},"echo":{"op":"echo","task":"route","input":{"text":"hello"},"chunks":[{"step":1}]}}}
```
