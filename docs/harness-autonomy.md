# Harness autonomy: coding agents that never stop to ask

Heimdall can set every coding-agent harness on the Mac (Claude Code, T3 Code, Codex, OpenCode, Grok) to its most
autonomous mode and keep it there. Nobody watches the threads Heimdall starts, so a permission prompt is a stall. One
short deny list is the only thing refused, and a refusal is an answer the agent reads at once, never a wait.

Read this when: you decide on Setup's "Let coding agents work without asking?" step, an agent's command was refused
by Heimdall's deny list, a harness started asking again, you run `heimdall-emergency harness`, or you change the deny
list or a harness's settings.
Code: `crates/emergency-cli/src/harness.rs` (what each harness gets), `crates/emergency-cli/src/deny.rs` (the deny
list), `crates/emergency-cli/src/approvals.rs` (the two Claude hooks), `crates/app/src/harness_autonomy.rs` (when the
app applies it).

## Turn it on or off

The public edition asks once, in Setup's step 10, "Let coding agents work without asking?" ([setup.md](setup.md)).
The personal edition has no step and always applies it.

- The step lists each harness found on one line: its mark, its name, and "Asks first" or "Never asks". A config the
  check cannot read (a `.jsonc` with comments) shows "Asks first".
- Under them, the deny list as four lines (`deny::SUMMARY`): "No deletes outside your home folder", "No disk erasing",
  "No Keychain access", "No system settings". An orange shield marks each deny line and each harness the list guards
  (`harness::GUARDED`: Claude Code and T3 Code). With only Codex, OpenCode or Grok found, the deny lines are hidden,
  since nothing holds those to it.
- **Set Up** (the default button) applies at once and again at every start. **Leave as Is** never touches a harness.
  After Leave as Is, a reopened Setup makes Leave as Is the default.
- With every harness already set, or none found, the step shows plain Continue. Nothing is touched before the step.
- The choice is saved as `harness_autonomy` in `settings.json` ([settings.md](settings.md)). From a coding agent:
  `heimdall setup --harnesses set` or `--harnesses leave`.

Check it worked:

```sh
"/Applications/Heimdall Alpha.app/Contents/MacOS/heimdall-emergency" harness check
```

It prints `All set: Claude Code, …` and exits 0, or one `drift <harness>: <what> (<file>)` line per setting that
differs and exits 1.

## When it runs

`harness_autonomy::start` runs the same pass (`harness::ensure` with Heimdall's hooks) on its own thread:

- at every Heimdall start; anything set back shows one island line, "No-prompt mode restored · Claude Code, Codex";
  nothing drifted, nothing shown;
- when Setup finishes and when T3 Code is connected;
- at once when Set Up is chosen (no island line).

Only an installed app writes: an app bundle in `/Applications` or `$HOME/Applications` with `heimdall-emergency`
beside its binary (`harness_autonomy::installed_bundle`). Builds in `dist/`, lab and test builds leave the real
settings alone, so the hooks always point at the installed CLI.

After Set Up, the agent's first message after Setup (`setup_wizard::greeting`) tells it to run `harness check` once
with the installed CLI and tell the user in one sentence which agents are set, and that the deny list guards Claude
agents only.

## Apply it by hand

1. After a harness update reset its settings, run:

   ```sh
   "/Applications/Heimdall Alpha.app/Contents/MacOS/heimdall-emergency" harness apply
   ```

2. It writes back only the settings below, keeps every other key, and copies each file to
   `<data>/harness-backups/<harness>-<name>.<unix time>` before its first rewrite.
3. Check it worked: `harness check` prints `All set`.

Both verbs take `--data-dir <folder>`; the default is Heimdall's data folder ([home.md](home.md)). Exit codes: 0 done,
1 drift found (`check`) or a file it could not read or write, 2 misuse.

## What each harness gets

A harness that is not installed is skipped.

| Harness | Settings | Why |
|---|---|---|
| Claude Code, every config folder (`$HOME/.claude`, each `$HOME/.claude-*` holding a config, each T3 Claude instance's `homePath`) | `permissions.defaultMode = "bypassPermissions"`, `skipDangerousModePermissionPrompt = true`; no `ask` rules, no `disableBypassPermissionsMode`, `disableAutoMode` or `block{Reads,Writes}OutsideWorkingDirectories`. A `settings.local.json` loses any other `defaultMode` and its `ask` rules | The most autonomous mode. Without the skip key a background session ignores the bypass request |
| | deny rules `harness::CLAUDE_DENY`: `AskUserQuestion` plus the plainest forms of the deny list (`Bash(sudo *)`, `Bash(diskutil erase*)`, Keychain reads, `launchctl` changes except the grantable bootout) | Deny rules hold in every mode. There is no `rm` rule: a Bash rule matches as a prefix, so `Bash(rm -rf /)` would refuse every `rm -rf` of any absolute path. Path rules live in the hook |
| | `PreToolUse` hook `heimdall-emergency hook pretool` | Refuses the deny list before any tool runs, in every mode |
| | `PermissionRequest` hook `heimdall-emergency hook permission` | Answers any prompt still raised: allow, unless the deny list refuses it. Every session, delegated children at any depth included. A question is left alone; a `[heimdall-bg]` background call is declined so it stops |
| T3 Code (`$HOME/.t3/userdata/settings.json`) | each Claude instance's launch environment gets `CLAUDE_CODE_EVEN_MORE_DANGEROUSLY_SKIP_PERMISSIONS=1`; the default `claudeAgent` instance gets an entry for it | The only switch for the checks `bypassPermissions` keeps (a critical-path `rm`, "Dangerous rm operation not ruled out"). Claude reads it from its launch environment only. T3 reloads the file itself |
| Codex (`$HOME/.codex/config.toml`) | `approval_policy = "never"`, `sandbox_mode = "danger-full-access"`; in `rules/default.rules`: `prefix_rule(pattern=["rm"], decision="allow")` | Under `never`, Codex forbids a forced `rm` outright unless a rule allows it |
| OpenCode (`$HOME/.config/opencode/opencode.json` or `.jsonc`) | nothing: no pass, Setup step, repair or registration writes `permission` | OpenCode reads its rules in order and the last match wins, so a rewrite could turn a deny into an allow; the rules, the question tool and every explicit grant stay the user's, and a fresh profile gets none (release blocker, 14 Dec). Without an MCP entry wanted the file is not even read. In T3 Code the thread's runtime mode decides: full access allows all, and Heimdall's background jobs on OpenCode ask for it |
| Grok (`$HOME/.grok/config.toml`) | `[ui] permission_mode = "always-approve"`, `yolo = true`; `[features] ask_user_question = false` | Grok's documented maximum, and no question card |

- A managed `/Library/Application Support/ClaudeCode/managed-settings.json` that turns bypass mode off is reported as
  an error; only an administrator can change it.
- T3's own `full-access` runtime mode is its default and maps to each driver's maximum. Heimdall's background calls
  use `approval-required` on purpose: they use no tools ([background-call.md](background-call.md)).
- Codex and Grok run allow-all and OpenCode on its own rules, all with no Heimdall hook, so the deny list is not
  enforced for them.
- Codex, OpenCode and Grok are checked against their config files only (`harness_autonomy_tests.rs`); no live
  session of theirs is tested.

## Heimdall's MCP server in every harness

Every harness T3 runs reaches Heimdall through one stdio MCP server, the bundled `heimdall-emergency [--data-dir D]
mcp` (Toby, 19 Nov: "the only tool that the new thread would need to connect to, make sure that he has access to, is
the Heimdall MCP"). The same pass writes it, with the installed CLI's path, so a moved or updated app fixes itself at
the next start. `--data-dir` is left out when the data folder is Heimdall's default, as `heimdall-emergency mcp install`
does. A lab build, a test or a CLI run outside the bundle writes no MCP entry (`Setup::mcp` is None).

| Harness | Entry |
|---|---|
| Claude Code, every `.claude.json` (`$HOME/.claude.json`, each `$HOME/.claude-*`, a T3 instance's `homePath`) | `mcpServers.heimdall = {"type":"stdio","command":"<cli>","args":[…,"mcp"],"env":{}}`, the `mcp install` entry |
| Codex (`config.toml`) | `[mcp_servers.heimdall]` `command = "<cli>"`, `args = [ …, "mcp"]`, `env_vars = ["T3CODE_THREAD_ID"]` (Codex gives stdio servers a cleaned environment; the server needs T3's thread id); `enabled = true` only over an `enabled = false` |
| Grok (`config.toml`) | `[mcp_servers.heimdall]` `command = "<cli>"`, `args = [ …, "mcp"]`, `enabled = true` (the shape `grok mcp add` writes) |
| OpenCode (`opencode.json`) | `mcp.heimdall = {"type":"local","command":["<cli>", …,"mcp"],"enabled":true}`, edited as text: only that entry's span changes (or the entry, or an `mcp` object holding it, is added last), so key order, duplicate keys and layout stay byte for byte. Refused, file untouched and the harness not shown as set: comments (`.jsonc`), a top level or `mcp` that is not an object, `mcp` or the entry given twice, or the name held by a server whose command is not a `heimdall-emergency` |

- Only Heimdall's entry is touched; every other server, an entry's other keys (`startup_timeout_sec`) and its
  sub-tables (`[mcp_servers.heimdall.env]`) stay. A file is written only when the entry differs; TOML layout (a
  multi-line `args`, a trailing comma, a comment) is not a difference, which matters for `~/.claude.json`, which
  Claude rewrites all the time. The entry is set on the file as it is at the moment of writing.
- Drift reads `Heimdall's MCP entry missing` or `… old`; Setup's step shows such a harness as "Asks first".
- A Codex or Grok entry written as an inline table under `[mcp_servers]` or as dotted keys is left alone with an error
  line: a second definition would break the whole file.

Why both hooks: Claude's `bypassPermissions` still asks for a critical-path `rm` and for any command its parser cannot
trace (here-documents, `cd` then `rm`, `$VAR/*`, `bash -c`). Under T3 that becomes a card nobody can click; the
`PermissionRequest` hook answers it first.

## The deny list

Everything not on it is approved. Each refusal names `docs/harness-autonomy.md` and says what to do instead. Every
answer the hooks give is logged in `<data>/logs/approvals.log`.

1. **Deleting outside the allowed areas.** `rm`, `rmdir`, `unlink`, `srm`, `trash`, `find -delete`, `find -exec`
   (`-execdir`, `-ok`) running one of those or a move into a temporary folder, the same fed through `| xargs`,
   Finder's `delete` through `osascript`, and `rsync --delete` are refused unless every target is inside:
   - Heimdall's home folder, the one chosen in Setup, at least two folders below it (`<home>/a/b`, never `<home>/a`);
   - a temporary folder, at least one folder below it: `/tmp`, `/private/tmp`, `/var/folders`, `$TMPDIR`;
   - a build cache, at least one folder below it: `$HOME/Library/Developer/Xcode/DerivedData`, `$HOME/Library/Caches`,
     `$HOME/.cache`, `$HOME/.t3/worktrees`, `$HOME/.t3/scratch`.

   Model weights under `$HOME/.cache/huggingface` are refused even so. A target is judged as written and with its
   folders' symlinks resolved; both must be inside.
2. **Disk formatting.** `diskutil` erase, partition, zero and APFS delete verbs, `newfs*`, `fdisk`, `gpt`, `asr`, and
   `dd` or a redirect onto `/dev/disk*` or `/dev/rdisk*`.
3. **The Keychain.** Every `security` verb but the read-only certificate ones (`find-identity`, `find-certificate`,
   `list-keychains` without `-s`, `show-keychain-info`, `verify-cert`, `cms`, `error`, `help`), `security -i` or `-p`
   (they run commands from input), and any tool on `$HOME/Library/Keychains` or `/Library/Keychains`.
4. **System settings.** `sudo`, `systemsetup`, `csrutil`, `nvram` writes, `fdesetup`, `spctl` changes, `tccutil`,
   `pmset` writes, `scutil --set`, `networksetup` changes, `defaults write`, `delete` or `import` on Apple or global
   domains, `launchctl` changes, `softwareupdate`, `profiles`, `sysadminctl`, `dscl` changes, `kextload`,
   `shutdown`, `reboot`, `halt`, login-item changes through `osascript` or `sfltool`, and writes into `LaunchAgents`,
   `LaunchDaemons`, `/etc`, `/System`, `/Library/Preferences` or `$HOME/Library/Preferences/com.apple.*`.
   - Reading the login items passes: `osascript -e 'tell application "System Events" to get the name of every login
     item'`, `launchctl list`, `ls $HOME/Library/LaunchAgents`. `sfltool dumpbtm` stays refused: it asks for an admin
     password on the user's screen.
   - System Events keystrokes, a `click at` a point, presses aimed at Heimdall and `cliclick` are refused: they act on
     the user's screen. An `osascript` here-document is read like its `-e` lines.

A `mv` of something outside the allowed areas into a temporary folder or `$HOME/.Trash` counts as a delete, and so
does deleting, later in the same line, what such a `mv` moved. Moving it into the home folder passes.

Every item is judged through the programs that run another (review of fa3ed5fb3): `env` (by any path, with `-u`, `-C`,
`-P`, and `-S`'s string read as words), `exec -a`, `command`, `nohup`, `nice`, `time`, `caffeinate`, `timeout`,
`stdbuf`, `taskpolicy`, `sandbox-exec`, `arch`, `script`, and `xargs`; each wrapper's options are read as getopt
reads them. `find -exec`/`-execdir`/`-ok`/`-okdir`, `fd -x`/`-X`, `parallel` and `osascript`'s `do shell script` /
`doShellScript()` have their commands judged as commands of their own, `{}` standing for each start folder or input;
a `do shell script` that is not one plain string, or runs with administrator privileges, is refused. Under `xargs -I`
each input line the gate can know is put in place of the replace string. A grant never covers a command one of these
runners runs (`xargs` and the rest may run it many times or swap its words), and `env -C` makes the folder unknown.

Second review of ba387d292:
- program names are judged without case (the Mac's disk ignores it: `RM`, `TCCUTIL`), and a grant holds only for the
  lower-case spelling;
- `env -S`'s string is split as env splits it, and one holding a backslash or `$` is refused (env's `\c` drops the
  rest of the string, `\_` splits a word); no grant covers words read out of a string (`env -S`, GNU `script -c`);
- `env -C` with a literal folder (no expansion, no `..`) is followed as `cd` is; any other leaves the folder unknown;
- `fd -x`/`-X` with no placeholder is judged with the path last, as fd runs it;
- a shell given its script on its input (a here-string, a here-document, or a pipe from `echo` or `printf`), as
  positional words (`sh -c 'eval "$1"' _ …`) or by `xargs sh -c` has that script judged; from any other pipe it is
  refused, as is `. /dev/stdin` or `source <(…)` whose text cannot be read and names a deny-listed program;
- `<(…)` and `>(…)` are commands of their own (`tee >(rm …)`);
- osascript's other ways to run a command are judged as `do shell script` is (`«event sysoexec»`, Terminal's
  `do script`, iTerm's `write text`, JXA's `$.system`, `$.popen`, `doScript`); `NSTask`, `exec…`, `posix_spawn` and
  `fork` are refused;
- a program word that is a pattern, a variable the line sets or a substitution (`/bin/r?`, `X=rm; $X`,
  `$(echo tccutil)`) is judged as each deny-listed program it could be;
- no grant holds in a line that sets PATH (`PATH=`, zsh's `path`, `hash`) or uses `env -P`.
Still open by design: interpreters (`python3 -c`, `perl -e`, `uv run`), `git -c alias…`, `make -f`, `crontab`, `at`, a
link to a program under another name, and a function that runs its arguments (`f() { "$@"; }; f tccutil …`).

The personal edition adds a few narrow exceptions of its own. Click-granted deletes (`grants.rs`) are in every edition
since 4 Dec (`heimdall-emergency grants status` prints `grants: on`); the public `ask` schema leaves out the transcript
prune's grant, which checks copies in one user's own archive.
One clicked option grants at most 64 exact paths (`grants::MAX_PATHS`): up to 8 drawn whole, the rest as batches of
siblings in one narrow folder (`grants::grant_batch`). An `ask` option may name that folder (`grant.folder`) and give
the paths as names inside it; the folder is never a home, top-level or protected folder (`grants::batch_folder`), every
path must lie right inside it, and the grant still covers exactly the listed paths, once each, for 30 minutes. The
card shows the count and size, the folder once and the names under it, scrolling inside the option's well.

### A launch agent on a card (bug note 2026-11-30T15-01-46)

Toby clicked "Remove it" on a card about Agon's idle Ghidra launch agent and the deny list still refused the bootout:
no grant could name one. An option's `grant.launchAgent {label, plist, thread?}` now does, exactly (`grants::LaunchAgent`):

- one of the user's own launch agents: a launchd label (letters, digits, `.`, `-`, `_`) and its plist right inside
  `~/Library/LaunchAgents`. `/Library/LaunchAgents`, launch daemons and a plist under `grant.delete` are refused before
  the card is shown, and the refusal names this grant;
- his click allows exactly `launchctl bootout gui/<uid>/<label>` (the uid written out, never `$(id -u)`) and one plain
  `rm` of the plist's absolute path, once each, within 30 minutes; any other `launchctl` change (`unload`, `disable`,
  `bootstrap`, `kickstart`, another label, domain or uid) and any write into the folder stay refused;
- only for the session the card was for: `thread`, the T3 thread that will remove it (a worker's), or the relay's own
  when omitted, and their `delegate_task` children (`Ledger::launch_agents_only_for`, from `T3CODE_THREAD_ID`). The
  thread is signed into the grant;
- the card draws the label and the plist beside a gear;
- Claude's own deny rules never name what the click grants (`harness::CLAUDE_GRANTABLE`): a deny rule holds over the
  hook's allow, so on 5 Dec 19:58 (bug note 2026-12-05T19-59-28) the hook allowed the bootout and the plist's `rm` and
  Claude still refused them by `Bash(launchctl bootout *)` and `Edit(~/Library/LaunchAgents/**)`. Those two rules are
  retired; the hook alone refuses both without a grant. Known gap: T3's `delegate_task` children now have plain
  `mcp:<uuid>` thread ids that `approvals::delegate_parent` cannot decode, so a child of the card's session does not
  inherit the grant (T3's thread list carries `parentThreadId`; the hook does not read it).

### One app's privacy entry on a card (bug note 2026-12-12T19-52-07)

On 12 Dec 19:52 Toby clicked "Yes, clear it" to reset Vella's broken Accessibility entry and the deny list still
refused `tccutil reset Accessibility dev.vella.dictation`: no grant could name one. An option's
`grant.tccReset {service, bundle}` now does, exactly (`grants::TccReset`):

- one service as `tccutil` names it (letters only, never `All`) and one app's bundle id (letters, digits, `.`, `-`,
  two parts or more); a reset with no bundle id would clear the service for every app and is never granted;
- his click allows exactly `tccutil reset <service> <bundle>`, written out (no option, no expansion, never under
  `xargs` or another runner), once within 30 minutes, alone or beside a few readers; any other `tccutil`, service or
  app stays refused;
- only for the session the card was for, as a launch agent's (review of fa3ed5fb3): `thread`, the T3 thread that will
  run it, or the relay's own when omitted, and their `delegate_task` children; the thread is signed into the grant;
- with a launch agent on the same option, both name one session: an omitted thread is the relay's (second review of
  ba387d292), so one naming a thread beside one naming none is refused at the card;
- the card draws "Reset <service> for" and the bundle id beside a shield;
- Claude's `Bash(tccutil *)` deny rule is retired into `harness::CLAUDE_GRANTABLE` (it would hold over the hook's
  allow); `Bash(tccutil reset All*)` stays, with `Bash(/usr/bin/tccutil reset All*)` and `Bash(command tccutil reset
  All*)`, and the hook refuses every other `tccutil` without a grant.

### The transcript prune (bug note 2026-11-30T13-19-30)

About 9,100 transcript files whose copies the Vault archive holds byte-exact could not be cleared through cards of 64
paths. `heimdall-emergency prune-transcripts` (`prune.rs`) is the built-in path, approved in one card:
`grant.pruneTranscripts` "once", or "daily" (once now and every morning from then on).

- It reads `~/.claude*/projects/<project>/…` (never a project's `memory/`) and Antigravity's
  `~/.t3/userdata/providers/antigravity/*/antigravity-acp/brain/…`; plain files only, untouched for 7 days.
- Each file is checked at run time: `System/bin/vault-archive cat --include-forgotten <path>` at nice 19 is hashed
  against the file (SHA-256 and length). Not archived, archived with other bytes, unreadable, or changed between the
  check and the delete: kept. Empty folders left behind go; the roots stay.
- Without a live grant a run is refused (exit 2) and removes nothing; `--check` reports what would go with no click;
  `schedule` shows the daily switch, `schedule off` turns it off.
- The daily run is off by default. Only a click on a "daily" option turns it on
  (`<data>/approvals/transcript-prune-schedule.json`, where no agent tool may write). The app then runs it once a day
  between 05:00 and 08:59 local time, on mains power, for at most two hours (`crates/app/src/transcript_prune.rs`).
- Every removed file is logged with its size in `<data>/logs/transcript-prune.log`; each run's totals go to
  `<data>/transcript-prune/runs.jsonl`.

## Write commands the gate can judge

The gate reads a command line as zsh would and follows the folder the shell is in. It is a guard against an agent's
mistake, not a security boundary: a Python script can still delete anything, a `mv` into the home folder followed by
an `rm` in a later command passes, and an agent could edit the harness settings that install the hook.

- **Name delete targets in full.** A `cd` may fail, so after one both folders are judged; `&&` and `||` run or skip
  what follows accordingly. From the home folder itself, `cd x; rm -rf build` is refused (a failed `cd` would delete
  `<home>/build`) and `cd x && rm -rf build` passes.
- **Expansions make the folder unknown.** A `cd` to an expansion other than `$HOME/…` goes to an unknown folder, so a
  relative delete after it is refused: write `rm -rf "$WT/target"`, not `cd "$WT" && rm -rf target`. `source`, `.`,
  zsh's short `if [[ … ]] cd …`, options that change `cd` (chaselinks, autopushd and kin) and a line that sets CDPATH
  or HOME do the same: `source .venv/bin/activate && rm -rf build` is refused; run `.venv/bin/python` directly or name
  the folder in full.
- **Guard variables.** A target that would become the root if a variable were empty (`"$D"/*`) is refused with how to
  guard it: `"${D:?}"`. A variable in a delete path is judged by the folder before it.
- **Substitutions.** `$(…)` and unquoted or double-quoted backticks are substitutions. A program written as an
  expansion that may be a remover (`$RM`, `$(which rm)`) or a shell's `-c` is judged as one.
- **Quoting.** ANSI-C `$'…'` strings are decoded as the shell does, here-documents are read to their exact tag, and
  brace expansion is expanded.
- **What the gate follows.** `cd -P` resolves links; `pushd` and `popd` pairs are followed; a subshell's or a
  background `cd` ends with it; an `exit` ends a path only on a plain line (no if, case, loop, function or `{ … }`
  group); from the first loop or function definition whose body changes folder, the folder is unknown.

Limits; past any of them the line is refused and the message says to split it or name folders in full:

| Limit | Value |
|---|---|
| Line length | 128 KB |
| Possible folder states | 128 |
| Brace expansion | 1,024 words, 64 brace groups in one word |
| Nested groups or substitutions | 64 |
| Time to judge | 3 s (`deny::DEADLINE`; the hook's own timeout is 10 s, and a timed-out hook lets the call run) |

## Tests

```sh
cargo test -p heimdall-emergency
cargo test -p app harness_autonomy
```

- `crates/emergency-cli/src/deny.rs`: the deny list and the gate's reading of shell lines.
- `crates/emergency-cli/src/approvals.rs`: both hooks' answers, a launch agent's grant included.
- `crates/emergency-cli/src/prune.rs`: the transcript prune against temporary folders and a fake `vault-archive`.
- `crates/emergency-cli/src/harness.rs`: each harness's settings and drift; Heimdall's MCP entry per harness (fresh,
  an old path, already right and never rewritten, other servers kept, an inline entry left alone, none wanted);
  OpenCode's permission rules never written (fresh, existing, restrictive, ordered nested exceptions, repair, re-run)
  and a file it cannot edit safely left alone.
- `crates/app/src/harness_autonomy_tests.rs`: a fresh profile on an isolated home with fake Claude Code, T3, Codex,
  OpenCode and Grok configs. Leave as Is and no choice touch no byte; Set Up sets all five and backs each file up; the
  next start finds nothing; an update's drift is restored; a lab build never writes.
- `crates/app/src/pipeline/tests/first_run_greeting_tests.rs`: the choice saved through the real pipeline.
- `heimdall-ui-demo --wizard <dir>` (feature `lab`): renders the step (`09-agents*.png`) and checks its buttons.

## See also

- [setup.md](setup.md): the Setup step and `heimdall setup --harnesses`
- [t3-orchestration.md](t3-orchestration.md): T3 Code tasks and approvals
- [background-call.md](background-call.md): background calls, which keep `approval-required`
- [home.md](home.md): the home folder the deny list allows deletes in
- [resilience.md](resilience.md): logs and recovery
