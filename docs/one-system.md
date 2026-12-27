# One system: Goals, Scheduled, Settled and job islands

Goals, Scheduled and Settled are three plan lists under one set of rules, kept beside the job islands that show
running work. This page owns the rules, the list files, proposals, responses, the record and how job islands stay current.

Read this when: you want to change what a plan list holds or draws, add a writer to a list, change how proposals queue,
expire or are refused, read the record, or change when a job island is updated.
Code: `crates/app/src/islands/` (`proposals.rs`, `guarantee.rs`, `live.rs`, `plan.rs`, `responses.rs`, `binding.rs`,
`stages.rs`), `crates/app/src/island_agent.rs`, `crates/app/src/plan_refresher.rs`, `crates/app/src/goals/proof.rs`;
drawing in `crates/islands/src/model/onesys.rs` and `crates/islands/src/mac/` (`goals.rs`, `scheduled.rs`, `settled.rs`).

## Rules the code holds

- A goal enters Goals only when the user points at one in their own words: `plan_edit add` (list goals) with their
  quote adds it at once. Goals take no proposals and no steps; nothing else adds to them (15 Nov).
- Nothing enters Scheduled without the user's own words: `plan_edit add` (list scheduled, due, quote) or
  `schedule_wake` with `user_asked`. Heimdall can suggest a time aloud. A click never
  records one. `proposals::propose` refuses every draft (`NO_SCHEDULED`, `NO_GOALS`), `plan_edit` propose, accept and
  decline are refused with the way in, the plan refresher writes nothing there, and a click on an old card changes
  nothing (`islands::responses`).
- Nothing settles without proof: a commit, a test run, an output file, an install, or the user's own quote
  (`goals/proof.rs`). A finished piece with none is claimed: drawn dashed, never counted.
- Running comes from open T3 turns: thread-bound job islands (`islands::binding`), their stage from tool calls
  (`islands::stages`). A goal's task lights blue only while a running job island names that goal (`goal`).
- Unsure is said: a running job island silent for 15 min dims and reads "not heard from in N min" (`guarantee::SILENT_S`,
  `onesys::SILENT`); the guarantee line reads "Not sure" when `checked` is over 30 min old (`onesys::SWEEP_STALE`).
- Only real blocks wait on the user: an open ask in Goals, a job island waiting or failed, a promise 30 min past its
  `due` and unticked (`guarantee::MISSED_S`). Proposals never wait on the user.
- A proposal queue left in a list's file from before 14 Dec is retired by the sweep, once, into the record (outcome
  "retired"); the list's promises, goals and items stay exactly as they are.
- Nothing animates at rest.

## List files

Each list is `islands/<list>.json` (`goals`, `scheduled`, `settled`) with the plan-island keys (`id`,
`preset: "todo"`, `list`, `title`, `icon`, `side`, `order`, `hidden`, `expanded`; unknown keys survive), plus `slate`
(epoch seconds of the clean slate), `proposals` (Scheduled only; a Goals queue left from before is retired into the
record by the sweep) and `removed` (`[{title, quote, at}]`, written by
`plan_edit` remove). Accepted entries carry `yes: {by: "voice" | "click", at, quote?}`.

- `goals.json`: `goals: [{id, title, icon, about, state: active|done|paused, now, moved, yes, tasks, ongoing?,
  finished?}]` and `items`, the asks. `about` is one line of what the goal is, `now` at most one line of where it stands
  (the agent's `plan_edit` move with status, or the Goals job). `tasks` is the step history from before 15 Nov: kept,
  never drawn, never written again. The asks are (something only the user can
  do now; drawn on Scheduled's guarantee line, not in Goals). An `ongoing` goal has no end: it is never finished or asked
  "done?". Field meaning and caps: [goals.md](goals.md).
- `scheduled.json`: `items`, promises, each with `due` (epoch seconds; an item without `due` is not drawn), optional
  `goal`, `icon`. `guarantee: {checked, waiting: [{id, title, line, goal, choices: [{label, action}], source}],
  unsure: [{id, title, line?, since?}]}`, written by the sweep. An unsure entry with `since` reads "<title> not heard
  from in N min" from the app's clock; a waiting entry's `line` leaves out the goal (the app draws it).
- `settled.json`: `items: [{id, title, done: true, at, kind: shipped|decided, goal, task, by, quote, proof?}]`,
  `proof: {kind: commit|test|file|install|quote, value, label}`. No `proof`: claimed. `by` is `goals` (the Goals job)
  or `job` (a closed job's report, `goals::settled::JOB_BY`). The newest 300 stay (`goals::settled::KEEP`).

Writers: every writer starts from `goals::ops::current` under the folder lock (the file, else its closed copy
`.closed-<list>.json`, else its kept copy `.kept-<list>.json`) and writes through `goals::ops::write_list`, which
refreshes the kept copy. Closing a list or `islands_remove` on one hides it (`hidden: true`), never deletes it;
`refresh_plan`, each plan refresher pass and `plan_edit show` bring it back (`islands::plan::reopen_closed`).

What each list draws (`crates/islands/src/mac/`): Goals, per active goal, its symbol on a dark disc (a loop when
ongoing, a thin blue ring while a job island of it runs), its name (two lines at most), its `about` on one line and its
`now` on one line after a small dot (green when it moved in the last day); no bar, steps or proposals. Scheduled: closed, the calendar icon and "Scheduled" only, never a row's date,
title, count or state; open, the guarantee line and the rows by time from `schedule::items` (the
user's items and Heimdall's `assistant_work`), each with its time, its owner ("You", or "Heimdall" for `owner:
"heimdall"`; a missing owner is the user's) and its repeat (`repeat_label`, else `repeat_ms`); Heimdall's rows are
read-only, without tick, detail or anything that opens. No proposal or Yes is drawn, whatever a file's `proposals` still
holds, so none is reported `seen`. Settled: the proved count since the slate while it is under 7 days old, else this week's, "N claimed",
7 day columns, today's newest 3 rows (`OPEN_CAP`) with proof chips, "› N earlier today".

## Proposals (retired 14 Dec)

What follows is the queue as it was from 2 Nov to 14 Dec, kept so the record and an old file still read. A
proposal was `{id, title, why, by, proposed, front?, shown?}` in Scheduled's `proposals` queue, oldest first
(`islands::proposals`), with `due` (required, in the future), optional `goal`, `icon`. Goals take none: a draft for
Goals is refused (`proposals::NO_GOALS`), whoever drafts it.
`title` at most 64 characters (`TITLE_CHARS`), `why` (the words behind it, shown when its title is clicked) at most 300
(`WHY_CHARS`). `by`: `heimdall`, `goals`, `refresher` or `slate`.

```mermaid
stateDiagram-v2
    [*] --> Queued: drafted
    Queued --> Front: first live entry
    Front --> Shown: seen response
    Shown --> Accepted: yes
    Shown --> Declined: no
    Shown --> Archived: 48 h after shown
    Queued --> Stale: no longer fits
    Queued --> Archived: queue over 12
    Accepted --> [*]
```

- `proposed`: when drafted. `front`: when it became the one on screen; Heimdall hears it then in one notice
  (`proposals::notice`). `shown`: when the islands app first drew it with its list open and on screen. Only `shown`
  starts the 48 h, so a list left closed never loses a proposal the user did not see.
- The front is the first entry not past 48 h; "+N" counts the live entries after it.
- A yes keeps the proposal's `id`: the promise joins Scheduled at its `due` (or the time the user named).
- At most 12 queue per list (`QUEUE`); beyond that the oldest unseen go to the record as archived.
- The sweep also takes out stale proposals: ones that would be refused if drafted now (a past time, already there).
- Refused when drafted: the same title already in the list, the queue or the record (equal once normalised, or both of
  at least 3 content words sharing 75 %: `goals::settled::same`); a title the user removed from that list (Goals and
  Settled: no expiry; Scheduled: 14 days, `goals::settled::REMOVED_DAYS`); a Settled proposal (Settled fills only from
  proof).

## Responses

The islands app writes these; `islands::responses` acts on them.

- `{island: "scheduled", kind: "seen", value: <proposal id>}`: the app drew this proposal (open, on screen,
  islands not hidden), once per proposal per app run. Heimdall stamps `shown`; nobody is told.
- `{island: "scheduled", kind: "approval", action, value: <proposal id>}`: `yes` accepts, `no` declines into
  the record; any other action changes nothing.
- `{island: "scheduled", kind: "waiting", action, value: <waiting id>}`: a choice on the guarantee line, applied to its
  source (an ask's proposal action, or Done or Drop on a missed promise; Done on a promise with a `goal` settles it with
  the click as proof), and the agent is told.
- `{island: "scheduled", kind: "due", action, value: <item id>}`: a promise fell due. It stays in Scheduled, drawn
  due; the agent hears it once per `due`.
- `{island: <viewer id>, kind: "report", ...}`: a report page in the viewer; see [viewer.md](viewer.md).

## The sweep

`islands::guarantee::run`, every 60 s (`PERIOD`) on its own thread: retires a Goals proposal queue left from before
15 Nov into the record (outcome `retired`, once), archives proposals past 48 h and stale ones, stamps
the next front (Heimdall hears it), then writes `guarantee` into Scheduled when it changed or every 5 min (`REFRESH_S`).
When the island agent has no usable account, its line is the first unsure entry ("Island updates").

## The clean slate and the record

Startup hides Goals, Settled and Crew in place and preserves their contents. A first run starts empty.
Older files can still carry a `slate` timestamp and earlier resets may have left copies under
`<islands root>/record/clean-slate-<YYYYMMDD-HHMMSS>/`. A missing timestamp no longer triggers a reset.

`<islands root>/record/proposals.jsonl`: one line per proposal that left without a yes, `{list, proposal, outcome:
"archived" | "declined" | "stale" | "retired", at}`. Titles there are never proposed again on that list.

## How job islands stay current

- Thread-bound job islands are code-driven. After every T3 pass (every 30 s, the tick in
  `crates/t3/src/workers.rs` `watch_inner`, and at once when a followed run's wait returns), the binding
  (`crates/app/src/islands/binding.rs`) reads each bound thread's new activity items, its sub-agents and any training
  run its commands point at into one reducer per run (`crates/app/src/islands/stages.rs`). It writes, with no model,
  what code owns: `stage`, `started`, `summary`, `progress`, the step history, counters, the latest picture and the
  `band` part. A weak stage (Reading, Editing) must hold 45 s before it replaces another (`stages::WEAK_HOLD_S`). A new
  run starts over.
- The island agent (`crates/app/src/island_agent.rs`) gets every bound island's signals after each sync and makes one
  stateless call per island for the words code cannot choose: the now line, the graphic, the icon, the title, the
  helpers' short names and the open target. It never sets a state (rules: [islands-capabilities.md](islands-capabilities.md#states-are-codes)).
  A call is due on a stage change, a run end, a new picture, any helper's state changing, a new eval, a status file
  change, something new the agent said, 5 new loss points (`LOSS_POINTS`, at most one such call per 10 min,
  `LOSS_EVERY`), or a 10 min heartbeat while the job works (`HEARTBEAT`; none while it rests). Per island: at least 120 s between calls (`MIN_GAP`) and 90 s after the
  first reason (`COALESCE`); one call in flight across islands. Without a credential, or with Background Tasks ▸ Island
  Agent off, a due island is looked at again after 10 min (`DEFER`).
- The plan refresher (`crates/app/src/plan_refresher.rs`) rebuilds the job islands that follow no thread; since
  14 Dec it proposes and adds nothing in Scheduled. Passes are at least 5 min apart (`PERIOD`, so at most 12 an hour).
  The user's own words or a `refresh_plan` request run a pass 5 min after the last one; other changes wait 15 min
  (`SLOW_LANES`), 30 min once the user has been quiet for an hour (`QUIET_LANES`, `QUIET_AFTER`). It reads no thread:
  each bound island is one read-only line in its prompt. It never reads or writes Goals or Settled. Items it leaves
  out stay as the user has them.

Fields a job island carries (`sent`, `goal`, parts) and when it leaves: [islands-capabilities.md](islands-capabilities.md).

## Check it

- `cargo test -p app islands::` (proposals, the sweep, the guarantee, legacy list preservation, responses, binding, stages).
- `cargo test -p app island_agent` and `cargo test -p app plan_refresher`.
- `cargo test -p islands onesys` (what the lists draw from their files).
- `cargo test -p app islands::helpers` and `cargo test -p app islands::journal` (helper states, the islands journal).

## See also

- [goals.md](goals.md): the Goals job that keeps each goal's status line and writes Settled.
- [islands-capabilities.md](islands-capabilities.md): what an island shows, job island fields, leaving rules.
- [mcp.md](mcp.md): the `plan_edit` tool.
- [viewer.md](viewer.md): the viewer and the report bridge.
- [background-call.md](background-call.md): the call path the jobs share.
- [settings.md](settings.md): Background Tasks settings.
- [../islands/README.md](../islands/README.md): the islands helper and its file format.
- [../islands/docs/island-style.md](../islands/docs/island-style.md): how item text is written.
