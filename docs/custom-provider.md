# The Custom provider: any OpenAI-compatible endpoint

One Custom provider takes any server that speaks the OpenAI chat-completions API: a hosted gateway, a self-hosted
model, or a local server on this Mac. You paste its base URL and, if it needs one, its API key. Its models then serve
the main agent and the background tasks alike.

Read this when: you add or change the Custom provider, debug a custom endpoint that does not show up, or want to know
where its key goes.
Code: `crates/app/src/custom_opencode.rs` (the relay-only app: Heimdall T3 and the public edition from 0.2), `crates/agent/src/provider.rs` (`CUSTOM`, the Keychain),
`crates/emergency-cli/src/harness.rs` (OpenCode's MCP entry), `crates/ui/src/mac/t3native_menu.rs` (the menu row).

## How each edition runs it

| Edition | Main agent | Background tasks |
|---|---|---|
| Heimdall T3 (`t3native`) and the public edition from 0.2 (`public` + `relay-only`) | OpenCode in T3 Code: pick `heimdall-custom/<model>` in Agent and Model | OpenCode in T3 Code: pick it in Background Tasks ▸ Model |
| Personal, public as alpha.2 (Pi) | Pi, directly ([models.md](models.md), `openai-compatible`) | `background_call`, directly ([background-call.md](background-call.md)) |

In the relay-only app (`custom_opencode::ROUTED`) the agent is a T3 Code thread and the background jobs are short T3 threads, so the endpoint reaches
both through OpenCode, which T3 Code runs as one of its providers. Nothing in OpenCode or T3 Code has to be set by hand.

## Connect (the relay-only app)

Agent and Model ▸ Custom Provider…, or Custom Provider… at the foot of Background Tasks ▸ Model and of each task's own picker, opens the connect panel: the base URL (for example `https://api.example.com/v1` or
`http://localhost:8080/v1`) and an optional key. Connect then:

1. Checks the URL: `https://`, or plain `http://` only for this Mac (`localhost`, `127.0.0.0/8`, `::1`). A URL with a
   user, password, query or fragment is refused, so it can never carry a secret.
2. Lists the models: `GET <base>/models`, the key as a bearer token. At most 250 are kept.
3. Tests: one chat completion (`POST <base>/chat/completions`, a few tokens, no stream) on the first listed model that
   is not an embedding, speech or image model. If the key is refused, the account has a problem, or the server is
   unreachable or down, Connect stops and nothing is written. If only that one model refuses, Connect goes on and
   logs it.
4. Keeps the URL and key in the login Keychain (provider `openai-compatible`), the same way as every provider key.
5. Finds OpenCode. It looks in T3's configured path first, then `~/.opencode/bin`, Homebrew, `~/.local/bin` and
   `PATH`. If OpenCode is missing, Heimdall runs OpenCode's own installer (`https://opencode.ai/install`,
   `--no-modify-path`), which installs it to `~/.opencode/bin/opencode`. `opencode --version` gives its generation.
6. Writes the key to `~/.config/opencode/heimdall-custom-key` (mode 0600), and adds one provider, `heimdall-custom`, to
   `~/.config/opencode/opencode.json[c]`. The provider's key is read from that file (`{file:…}`); the settings file
   never holds the key. The file is edited in place, one member at a time, and backed up to `<data>/harness-backups`
   first: its comments, its key order (a permission rule's order is its precedence) and every byte Heimdall does not own
   stay as they are. Heimdall owns only its provider's entry and a title model of its own (`small_model`). A file it
   cannot edit exactly, or an entry under `heimdall-custom` it did not write, stops Connect before anything is written
   (`check_opencode`).
   - OpenCode 2: `providers.heimdall-custom` with `package: "@opencode/ai/providers/openai-compatible"` and
     `settings: {baseURL, apiKey}`.
   - OpenCode 1: `provider.heimdall-custom` with `npm: "@ai-sdk/openai-compatible"` and `options: {baseURL, apiKey}`.
     OpenCode 2 also reads this shape.
   - OpenCode's provider lists are the user's and are never widened. If an `enabled_providers` allowlist leaves
     `heimdall-custom` out, or `disabled_providers` names it, Connect stops with nothing written and says which list to
     change. Disconnect leaves both lists as they are.
   - OpenCode's `permission` rules are the user's too: Connect neither adds nor changes them. Inside T3 Code, a
     thread's runtime mode sets OpenCode's rules. The relay and the threads the user or Heimdall's agent start keep their
     own modes. Heimdall's unattended background jobs on OpenCode ask for `approval-required`, like every other
     background job (`background_t3::runtime_mode`); they use no tools and stop at the first tool item.
7. Turns on T3 Code's OpenCode instance in `~/.t3/userdata/settings.json` (`providerInstances.opencode`,
   `enabled: true`, `config.binaryPath`), leaving every other instance and setting alone. T3 Code reloads that file by
   itself, and leaves OpenCode off until something turns it on.
8. On OpenCode 2, runs `opencode reload`, so a running server reads the new provider.

A coding agent can do the same without the panel: `Heimdall setup --provider custom --custom-url <base URL>`
(`--custom-key-env VAR` for a key) runs these same steps in the relay-only app.

T3 Code then lists the models as `heimdall-custom/<model>` under OpenCode. They appear in Agent and Model and in
Background Tasks ▸ Model like any other T3 model. Connecting adds T3's OpenCode instance to `allowed_accounts` when that list is set, and makes the tested model the main agent's and the background tasks' model when none is chosen. A background job on
such a model is launched with no `options`: these models list no effort option in T3, and T3 refuses an option a model
does not have.

A relay running on OpenCode needs Heimdall's MCP entry in OpenCode's settings. OpenCode is one of the harnesses Setup's
Connect T3 Code step writes (`harness::MCP_HARNESSES`), and the relay writes it before it moves there. OpenCode's MCP
sessions do not name their T3 thread (T3 runs one shared OpenCode server), so the relay binds with a one-time token,
as it does on Codex and Grok. The token is the last line of the relay's brief. A local model may spend minutes on its
first turn: while T3 says that turn runs, Heimdall waits up to 20 minutes and starts no other relay thread
([claude-relay.md](claude-relay.md), "Takeover: the first message").

Disconnect removes the provider from OpenCode's settings, deletes the key file and clears the Keychain items. T3's
OpenCode instance stays on.

## Failures

Failures use Heimdall's background failure kinds (`background_gate::Fault`):

| What happened | Kind | Panel says |
|---|---|---|
| DNS failure, offline, no route to the host | `Offline` | Can't reach the host: check the network |
| Refused or reset connection, timeout, 5xx | `Down` | The host did not answer, or is down or busy |
| 401, or the key named as invalid | `Gone(SignIn)` | The host refused the key |
| 402, or billing words | `Gone(Billing)` | The account's payment or plan needs attention |
| 429, quota or rate-limit words | `Spent` | Out of quota or rate-limited |
| Another 4xx (a model that does not exist) | none | The server's own message |

A network drop (`agent::net::is_network_drop`) is never an account failure, whatever else its text says.

## The key

The key exists in two places: the Keychain, and the 0600 file OpenCode reads. It never appears in a log line, an
error, OpenCode's settings or T3's settings. If a server echoes the key back in an error, Heimdall replaces it with
`[key]` before showing or logging the message. The tests in `custom_opencode_tests.rs` check each of these.

## A local model stays local

Bug note 2026-12-06T13-26-58, point 3. The user's rule: with a local model chosen, the relay never goes to the cloud by
itself. A local model is one of OpenCode's local providers (`heimdall-custom`, `ollama`, `lmstudio` and the like) on an
OpenCode instance (`local_fallback.rs`).

- A relay start on a local model tries only that model. Other harnesses, and the OpenCode instance on another model
  (what T3 runs when it does not list the chosen one), are held back.
- When the local model does not answer, Heimdall asks once, with a card and one spoken line: "Your local model isn't
  answering. Use a cloud model meanwhile, or keep waiting?" Keep waiting, or closing the card, keeps trying the local
  model and asks nothing more until it has answered once. Use a cloud model starts one now and sets
  `local_cloud_fallback` in settings.json. From then on a stall falls back by itself with no card. There is no menu
  row; setting it back to false in settings.json restores the ask.
- In Heimdall T3's outage (its runs keep failing), only the local model is checked, and no card counts down to a cloud
  model. With the yes remembered, the relay goes to the first model that passes its check, with no card.
- OpenCode's title model (`small_model`) is set to the chosen local model, so a thread's title never goes to a model
  OpenCode picks for itself. Connect sets it to the tested model when none is set, and every relay start on a local
  model sets it to that model. A cloud title model the user chose stays. Disconnect removes the Custom provider's own.

## Not covered yet

- Setup has no Custom tile in Heimdall T3 (its steps have no Providers page). The menu row is the way in until the
  Setup redo.
- OpenCode 1 has no `opencode reload`. A server T3 already runs picks up a changed model list only after T3 restarts
  that instance.
- The relay running on a cloud model after the yes does not return to the local model by itself. The next relay
  start (Agent off and on, or a restart) tries the local model first.
- A changed `small_model` reaches a running OpenCode server only when T3 restarts that instance (OpenCode 1 has no
  reload). Whether OpenCode 2 reads `small_model` is untested.
