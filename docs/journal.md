# The journal (t3 edition)

Heimdall keeps everything it hears, decides, sends, shows and speaks, and everything its agents write back, in its
own store: `<data>/journal/YYYY/MM/DD.jsonl`, one append-only file per local day. It is never compressed and never
pruned ("we want to store everything… tool calls and reasoning… it's okay if we are going to double the
data"; "we don't have to compress it"). Code: `crates/journal` (format, writer, reader, T3 capture, salvage), and the
t3native edition's `crates/app/src/journal_t3n.rs`. Personal and public editions compile none of it.

## A line

One JSON object per line, field order fixed (`heimdall_journal::Record`):

```
{"v":1,"key":"t3:<thread>:<item>[:call|:result]" | "hd:…" | "pi:…","t":<wall ms>,"host_ns":<screen recorder clock>,
 "kind":"…","actor":"the user|heimdall|agent|crew:<name>|tool|t3|speaker:<name>","thread":"…","run":"…","pos":<T3 position>,
 "harness":"claudeAgent|codex|grok|pi","account":"<T3 provider instance>","model":"…","text":"…","data":{…},"refs":[…]}
```

Kinds: `heard`, `verdict`, `wake`, `sent`, `user_message`, `agent_message`, `reasoning`, `tool_call`, `tool_result`,
`spoken`, `shown`, `notice`, `task_result`, `crew_reply`, `harness`, `compaction`, `error`, and any other T3 item type
by its own name (`checkpoint`, `notification`, …), kept whole.

- Tool calls and results are complete (T3 caps one item near 1 MB; the journal adds no cap of its own).
- Images never sit in a line: they go to the archive's `images` store by sha256 (session `session-journal`) and the
  line keeps `{"type":"image","img":<sha256>,"mime","bytes"}` in place and in `refs`. The store takes PNG, JPEG and
  WebP; a GIF, BMP or ICO is converted to PNG for it (`"from":"image/gif"`), and anything else (SVG, HEIC, a type the
  store refuses) is kept as `<data>/journal/images/<sha256>.<ext>` with `"in":"journal"`. An image never stops capture.
- Secrets are masked in tool calls and results (text and data): API keys, `Bearer`/`Basic` credentials, secret
  `name=value` values (the tool log's redaction) and PEM private-key bodies become `[redacted]` (integrator, 20 Nov;
  the Vault rule "never expose credentials").
- Reasoning is whatever the provider exposes: Claude's summary text; when only an encrypted form exists the record has
  `data.opaque = true` and no text (design facts §1).
- `host_ns` (capture's mach host time) is set on Heimdall's own events, so footage joins by it. Items read back from
  T3 have only wall time.

## Writing

- One writer: it holds `<data>/journal/.lock` (`flock`), and a salvage refuses a journal whose lock is held. A line
  goes out in one `write`; files are flushed to the device (`F_FULLFSYNC`) at most once a second by a flusher thread,
  outside the writer's lock, the archive's bound for capture. An app crash loses nothing; a power loss at most
  the last second.
- A record whose key the day file already holds is skipped, so a capture pass repeated after a crash writes nothing
  twice.
- A torn last line (power loss mid-write, or a short write on a full disk, after which the file is reopened) is closed
  with a newline before the next append. It stays in the file as one
  unreadable line the reader counts and skips; nothing is truncated.

## Hooks (Heimdall's own events)

`heimdall_journal::hook`, installed by `journal_t3n::attach` at the first T3 attach (never in a lab run). A hook only
queues its record: the `journal-hooks` thread takes images out, masks tool secrets and appends, so no caller waits on
the disk. Each hook records once the thing happened:

| kind | where |
|---|---|
| `heard` | the spool's `observe_local` (crates/agent/src/lib.rs) |
| `wake` | a wake taken (same file; relay mode too) |
| `user_message` (typed) | a typed message taken (same file; relay mode too) |
| `notice`, `task_result`, `crew_reply` | `Bridge::notice` once kept (not a 24 h repeat); the notice outbox once stored and card answers once committed (crates/agent/src/actions.rs); all keyed `hd:notice:<id>`, so one notice is one record |
| `sent` | `deliver_permitted` once the harness accepted the wire; `hold_input` when input is handed to the relay (`to: relay`) |
| `verdict` | the decider's `send_decision` (crates/app/src/pipeline/send_worker.rs) |
| `spoken` | `Tools::speak` once queued on the Mac (`to: mac`); the phone route once the phone took it (`to: phone`) |
| `shown` | the agent's island lines (crates/app/src/mcp_actions.rs `Sink::notice`) and pipeline cards (crates/app/src/diagnostics.rs `ui_record`) |

## T3 capture

On a thread of its own (not the agent runtime), the relay threads (each relay title through `t3_thread_list`'s
`titleContains`, every page; top level and created over MCP, as `t3::orchestrator`'s relay shell) and every crewmate
thread (from `agent/crew.sqlite`) are read through `t3_thread_read`'s activity view from a durable position per thread
(`<data>/journal/cursors.json`):

- a thread never read starts at its first item (`afterPosition: -1`; without a position T3 answers its newest page);
- pages of 20 items at T3's 20 000 characters per item; a page over the app's 4 MiB T3 transport bound is read again
  with half the items;
- read when Heimdall sends into the thread or hands input to the relay, every 5 s while a run is active, and once a
  minute otherwise (a run the user starts by typing in T3 is found by that read); a failing read waits 5 s, doubling to 10
  minutes; a deleted thread is dropped; an archived relay, a retired crewmate or a crewmate's replaced thread is caught
  up once more, then dropped;
- only finished items: a page stops at the first unfinished item of the thread's active run; an item left unfinished
  by a run that is over is written with the status it has;
- cut text is joined by `itemId` + `textOffset`; a continuation T3 does not complete marks `data.t3.text_incomplete`;
- harness, account and model come from the item's own run (`recentRuns`, the last 50); a change between runs is a
  `harness` record at the new run's first item;
- the cursor is saved only after the records it covers are flushed to the device.

Not captured from the activity view: shell exit codes and item start/end times (T3's text drops them; the salvage tool
reads them from T3's database). Worker threads and crew sub-agent child threads are not followed.

## Reading

`heimdall_journal::JournalRead` (`query`, `thread_view`, `tail`, `since`) over `Journal::open(data)`; records come
back ordered by time, one per key. A range reads one day file either side (a file holds the local dates of the zone
it was written in). `MemJournal` implements it in memory for tests of views. `heimdall-journal stats <data>` prints
records and bytes per day and kind.

## Salvage

`heimdall-journal salvage --pi-session <path> --t3-threads <id…|@file> --t3-db <path> --out <dir>` converts Pi's
session and relay threads (read from a T3 database file, read-only) into `<dir>/journal`, images into `<dir>/images`,
and prints counts per kind, what did not map, and bytes per day. Idempotent; files are private (0600, folders 0700);
unreadable lines already in a day file are carried over; it refuses a journal a running Heimdall holds. Results of the run on copies:
`lab/journal-salvage/README.md`.
