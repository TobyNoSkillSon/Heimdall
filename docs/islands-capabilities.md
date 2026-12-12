# What an island can show

The fields and parts an island carries, how a job island follows its work, and when it leaves. For the island agent,
the plan refresher, the island checker (`scripts/refresher-check` reads this page) and any agent that puts islands on
the user's screen.

Read this when: you want to put or update an island with `islands_put`, pick a part for the work, bind an island to a
T3 thread, know why an island left or stayed, or read what is up with `islands_list`.
Code: `crates/agent/src/mcp_contract.rs` (`islands_put`, `islands_list`, `islands_remove` schemas),
`crates/app/src/islands/tools.rs`, `crates/app/src/islands/binding.rs`, `crates/app/src/islands/kept_report.rs`,
`crates/app/src/islands/list.rs`, `crates/app/src/islands/helpers.rs` (helper states),
`crates/app/src/islands/journal.rs` (the islands journal), `crates/islands/src/mac/parts.rs` (the renderer).

## Two kinds of island

- **Job island** (right side, the default): one piece of work. A thread, its sub-agents and the background work it
  started are one job; the island shows that job's live state and progress, one per thread.
- **Plan island** (left side): Goals, Scheduled and Settled, fixed lists with fixed icons and no thread
  ([one-system.md](one-system.md)).

The viewer is a separate island for one file: [viewer.md](viewer.md).

## Job island fields

Tool arguments of `islands_put` (only `id` is required; it merges into the island with that id, and an empty list
clears it). Rows marked *file* are not arguments: the app writes them into the island file. How the words must read:
[island-style.md](../islands/docs/island-style.md).

| Field | What it is | Limit or rule |
|---|---|---|
| `id` | stable key (`task-…`, a plain name) | 64 characters; never shown |
| `title` | the thing, 1–3 words | 40 characters; checked |
| `state` | `running`, `waiting`, `done`, `failed` | |
| `stage` | 1–2 words, what it is doing now | checked |
| `summary` | one plain line | 110 characters; checked |
| `steps` | `{title, state}` timeline of the current phase | 20; states `done`, `now`, `todo`, `failed`; several `now` when parallel |
| `items` | `{title, group, done}` plain list | 30; groups `running`, `waiting`, `discussed` |
| `kv` | `{label, value}` pairs | 8 |
| `image` | a picture of the result | must be a real file; a missing one is left out and the answer says so |
| `open` | a URL or file, shown as a button | what a click opens |
| `icon` | an SF Symbol name or a tiny SVG | 2,048 bytes (`ICON_SVG_MAX`); see island-style.md |
| `parts` | the open island's content (below) | 20 |
| `side` | `left`, `right` or `top` | running work docks right |
| `expanded` | whether it is open | the user's clicks change it too |
| `thread` | binds it to a T3 thread | see below |
| `sent` | what the job was sent to do | one line, 110 characters; written once, never replaced |
| `goal` | the Goals id it serves (`plan_edit show`) | a chip; lights that goal while it runs |
| `progress` (*file*) | 0 to 1 | code's measured share; absent when there is no count |
| `helpers` (*file*) | the island agent's short names for the thread's sub-agents, by helper id (`[{id, title}]`) | the band puts each on its helper's row |
| `summaryAt` (*file*) | when the island agent's now line was first written | a line 10 min old draws dimmed with its age |
| `attention` (*file*) | `waiting` or `question` | pulses the closed island every 6 s until opened |
| `provider`, `model` (*file*) | who runs the bound thread: T3's `providerInstanceId` and the latest run's model | the header wears that provider's mark (Claude, Codex, Antigravity; a neutral mark else), the meta row names the model |

Open, a job island shows its content and one bottom row: the open target's chip on the left; the stage, a live graphic
and the duration on the right. A thread's job island (with Heimdall's `band` part) is a status card instead
(`crates/islands/src/mac/steps.rs`, 22 Nov): the now line first (what it is doing, the question it waits on, or why it
failed, in its state's colour, up to three lines; night1130), then the graphic, the plan's step in hand ("3/5 Benchmark
32 lines") and the last three things the job did ("Edited pocket_engine.mm", "Ran tests, 12 passed"), one compact row
each, a meta row (model and how much it did, "42 tools · 6 files", on the left; how long on the right), a thin bar of its
stages and the step list (newest at the bottom, past tense once finished, each with its length; three rows under a
log). Every provider's thread gives these: Claude's tools and TodoWrite, Codex's commands, reasoning and plan,
Antigravity's reasoning, multi-line commands and todo list (bug notes 2026-12-07T21-28-57 and 21-30-06). Closed it is a
one-line pill: the provider badge, the title and one word ("Failed", "Stopped", the stage or share). A `kv` value that is a share (`7/12`, `42%`) gets a bar; a number the agent rewrites
(`41 GB`, `31 it/s`) grows a sparkline. The full file format: [islands/README.md](../islands/README.md).

## Bound to a thread

- `thread` binds an island to a T3 thread. Every task Heimdall starts gets its job island before the call returns:
  running, docked right, titled from the task title as a placeholder, id `task-<title>`.
- The binding then keeps state, stage, clock, progress, the band and the thread's questions in sync, through new runs
  too (a new run starts over). The island agent writes the now line, the graphic, the icon, the title (over the
  placeholder and its own earlier name, never over a name `islands_put` gave), the helpers' names and the open target.
  Cadence and triggers: [one-system.md](one-system.md).
- A picture the work produced is copied into the islands folder (`pictures/`), since files in `/tmp` vanish.
- A message sent to a task (`t3_thread_send`) that starts a new run brings its job island back.

## States are code's

Every state on a job island is computed in code from the job's real thread; the island agent writes only words (the
now line, short names, the title, the graphic). Islands audit, 17 Nov (`lab/islands-audit/`): 74% of hand-checked
updates were true, most others showed a wrong state, the worst being a stopped helper drawn as a red cross for hours.

A **helper** (sub-agent) is in one of seven states (`islands::helpers::State`), read from T3's own words: the parent
thread's `subagent` items (native sub-agents; the open ones re-read by id each pass) and its sub-agent list (delegated
tasks, sub-agent threads). No clock decides one.

| State | When | Band row |
|---|---|---|
| `working` | its item is running, or its thread's run is active | lit white dot |
| `waiting` | it asks (a live request on its run; T3 `waiting` with its own work pending is working) | orange dot |
| `finished` | completed (or settled idle) | grey tick |
| `failed` | T3 says failed | red cross |
| `stopped` | interrupted or cancelled | grey stop |
| `replaced` | stopped, and a new helper started within 30 s of the stop (`REPLACED_WITHIN_S`) | grey swap |
| `unknown` | the data cannot tell (a delegated helper idle between turns, a status T3 has not named) | grey question mark |

When an item and a list entry name one helper, a question wins, an `unknown` word gives way, and between a working and
an ended word the newer change wins. Helpers are numbered by start as letters (`a`, `b`, …) so an id never grounds a
number on the island. The band draws four rows (at work first, then unknown, then the newest ended), and carries
`working` and `counts` for every helper; the island writer gets every helper (no cap) and `helper_counts`.

The **job** (`island_agent::job_of`): `working` while T3 runs its turn, a helper works or asks, or a background command
it started is open; `waiting` on a question; `finished`, `failed` or `stopped` once over; `unknown` when nothing says
(its turn ended and nothing is known to run). The island's own colour still follows the binding (`sync_patch`); a
whole job interrupted still reads red "Stopped" until its next run starts (not changed by this round).

The island agent: its `state` is ignored; a body with a failure mark (✗, `class="bad"`) where the signals say nothing
failed is refused (one repair turn); its goal is the brief itself, never Heimdall's task preamble
(`stages::brief_of`); the previous island comes with `age_min` and `old` (10 min), and the island draws an old now line
dimmed with its age. It is woken by anything new the agent says, any helper's state changing, a stage, a picture, a
question, the end, the first moment a working job has something to show (a job that never leaves Reading, Editing
or Building was never drawn: bug note 2026-12-07T21-28-57), its plan's next step, and every 10 min while the job works
(never at rest). It reads the job's last actions, its plan, its latest reasoning line and its tool and file counts.

## The islands journal

Every island state and every click, kept (`islands-journal.sqlite` in Heimdall's data folder, `islands/journal.rs`).

- `states`: one row per state of an island: id, kind (`job`, `list`, or the islands app's preset), maker (its thread,
  the island agent's run, who named it, as far as the payload says), the full payload (zstd JSON), `shown_at`,
  `changed_at` (the next state replaced it), `closed_at` and `closed_how` (`click` when a close click on it came within
  30 s, else `app`). A change of the clock alone (the band's segment lengths, `updated`, `ended`) is no new state.
- `interactions`: one row per response (clicks, opens, ticks, closes, approvals) and per answer on the notch card,
  with the state it was made on.
- Written by the islands watcher (every island file, whoever wrote it, and every response it consumes) and the
  binding's answer job. Append-only: rows are never deleted; a state row only gets its end stamped. Kept like the
  archive. No screenshots yet.
- Export: `Heimdall --islands-journal export [--since YYYY-MM-DD] [--out FILE]` writes JSON lines in time order
  (`{"type": "state", …, "payload": {…}}`, `{"type": "interaction", …}`).

## When a job island leaves

- At once when its thread is archived (`task_cancel`) or deleted in T3.
- Done, 60 s after its result reached the user (`binding::RESULT_GRACE`): the run's final notice was delivered to
  Heimdall, which spoke it or showed it on the island. That minute counts whether the user is at the Mac or islands are
  hidden; it waits while the user has the island open and restarts when it is closed. A result told before the
  island's current run started does not count.
- Done without a told result: after 2 min shown closed (`DONE_SHOWN_FOR`), or 30 s after the user opened and closed it
  (`DONE_AFTER_OPENED`). Hidden time does not count.
- Archived (self-close, `task_cancel`): a done island with no file leaves at once unless its result was told; told,
  it keeps the grace above (bug note 2026-11-21T21-07-15).
- Failed and waiting islands stay. Waiting means a question or approval found in T3, never T3's word "waiting" alone
  (that is a finished turn holding its own background work); its "waits on you" bell opens the thread in T3 (`t3link`).
- In every state, a click on a job island's provider mark opens its thread in T3 (`threadLink`, written by the binding;
  `model/header.rs`); the mark lifts a faint disc and shows the pointing hand under the pointer.
- A done island that delivered a file (its `open` target, else the page, document, picture or recording its final reply
  named, else its picture) turns in place into a report island (`kept_report.rs`): its title and icon, the green check
  (`preset: "result"`), its open button, unbound. It stays until the user closes it or tells Heimdall to:
  opening it keeps it, and no cap sends old ones away. A file the user already opened from it after it finished, or a job with no
  file, goes as before. Every such file is also written to Settled as its proof.
- Viewers and report islands are never bound, so none of this closes them, and nothing else does: a document island
  goes only when the user closes it or tells Heimdall to ("I want them to disappear only when I close
  them or I tell you to close them. I don't want them to just vanish.").
- The islands app's own backstop for jobs (night1130, `tidy.rs`): a closed done or failed job island whose file nobody
  touched for 30 min or 2 h leaves by itself (`closed` response, action `aged`: Heimdall unbinds it and hands its
  thread over as for a close, and says nothing). A failed island's pill says only "Failed"; the reason is the first
  line of its open card.

## What is up: `islands_list`

Read-only (`crates/app/src/islands/list.rs`): one line per job, viewer, kept report or other island with its id (for
`islands_remove`), kind, bound task, state, time up, time since it finished, open or closed on screen, and for a done
job whether its result was told and when it leaves. Hidden islands are left out; the shown plan lists come in one line.

```
job 'Voice isolation' (id task-voice-isolation, task mcp:…): done 23 min ago, up 41 min, closed on screen, result told 22 min ago; leaves 1 min after that unless the user has it open.
```

`islands_remove` closes islands by id; on a plan list it hides the list instead.

## Parts

The `islands_put` description names the first nine; the renderer also draws `progress`, `html`, `band`, `timeline` and `crew`.
Consecutive buttons share a row, at most three.

| Part | Shape | Use it for |
|---|---|---|
| `text` | `{type, value}` | a question or a line the thread asks (with `t3q: true`) |
| `stat` | `{type, value, unit, baseline: {label, value}}` | one big number |
| `bars` | `{type, items: [{label, value, highlight}], unit, max}`, 6 drawn | a comparison |
| `line` | `{type, points, unit}`, at least 2 points | a trend |
| `list` | `{type, items: [{id, title, value}], selected}`, 6 drawn | a choice; the pick comes back as a notice (`kind: list`) |
| `image` | `{type, path}` | the latest result |
| `button` | `{type, label, action}` | a one-click answer; comes back as a notice |
| `toggle` | `{type, id, label, on}` | an on/off setting; the change comes back as a notice |
| `slider` | `{type, id, min, max, step, value, unit}` | a value; the change comes back as a notice |
| `progress` | `{type, value}` | a bar from 0 to 1 |
| `html` | a fragment with a `fallback` | a model-drawn body ([model-html.md](../islands/docs/model-html.md)) |
| `band` (code only) | `{type, code: true, state, helpers: [{title, state}], segments: [{title, secs}], log, plan: {step, total, title}, tally: {tools, files}}` | a thread island's helper rows, stage ribbon, last actions (`log`, while running), plan step and counts (`stages::worklog`) |
| `timeline` | `{type, from, now, blocks: [{start, end, kind, title, line}]}` | the Day Timeline (`crates/islands/src/model/timeline.rs`) |
| `crew` (code only) | `{type, mates: [{name, role, state, next, last, icon}]}` | the Crew island (`crates/islands/src/model/crew.rs`, [crew.md](crew.md)) |

Pick by what the work is: a count is a progress bar or a stat; a sequence is a timeline of steps; a result is an image
or an open target; nothing repeats what another element shows.

## See also

- [island-style.md](../islands/docs/island-style.md): how titles, stages, colours and icons must read
- [one-system.md](one-system.md): the plan lists and how job islands stay current
- [viewer.md](viewer.md): the viewer island
- [model-html.md](../islands/docs/model-html.md): HTML bodies and the status file
- [islands/README.md](../islands/README.md): the file protocol and CLI
- [t3-orchestration.md](t3-orchestration.md): starting and following T3 tasks
