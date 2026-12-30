# One system: Goals, Scheduled, Settled and job islands

Goals, Scheduled and Settled are three plan lists under one set of rules, kept beside the job islands that show
running work. This page owns the rules, the list files, proposals, responses, the record and how job islands stay current.

Read this when: you want to change what a plan list holds or draws, add a writer to a list, understand how old proposals are retired, read the record, or change when a job island is updated.
Code: `crates/app/src/islands/` (`proposals.rs`, `guarantee.rs`, `live.rs`, `plan.rs`, `responses.rs`, `binding.rs`,
`stages.rs`), `crates/app/src/island_agent.rs`, `crates/app/src/goals/proof.rs`;
drawing in `crates/islands/src/model/onesys.rs` and `crates/islands/src/mac/` (`goals.rs`, `scheduled.rs`, `settled.rs`).

## Rules the code holds

- Use `plan_edit` to record a goal or scheduled promise the user requested in their own words.
  A scheduled wake uses `schedule_wake` with `user_asked`. A suggestion alone creates no entry.
- Settled records use [evidence](goals.md) such as a commit, test result, installation, file or quoted decision.
- Job islands follow T3 activity. A waiting job appears on Schedule when it needs the user. A question
  addressed to Heimdall stays with the agent. Failed jobs also appear. Goal questions are excluded.
- An unfinished, unlinked Schedule item at least 30 minutes overdue can appear as missed, with Done and Drop
  actions. A running job silent for 15 minutes is marked uncertain.

## List files

The plan lists use `goals.json`, `scheduled.json` and `settled.json`. The [list store](../crates/app/src/goals/ops.rs)
preserves closed and kept copies. Closing a list hides it. Use `plan_edit show` to reopen the requested list.
`refresh_plan` syncs Schedule from wakes and reminders. It makes no model call.

## Responses

The [response handler](../crates/app/src/islands/responses.rs) routes a `waiting` choice to its source and
reports the outcome. A report in the [viewer](viewer.md) sends a `report` response. An old proposal’s `seen`
event does nothing. A click on a stale Scheduled suggestion can notify the agent but cannot add a promise.

## The sweep

Every minute the [sweep](../crates/app/src/islands/guarantee.rs) silently moves old proposal queues into the
record, checks for promises already fulfilled and updates Schedule. It writes the waiting and uncertain lists
when they change or at least every five minutes. Proposals no longer have an approval or expiry cycle.

Startup hides Goals, Settled and Crew in place and preserves their contents. A first run starts empty.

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
  `LOSS_EVERY`), or a 5 min heartbeat while the job works (`HEARTBEAT`; none while it rests). Per island: at least 60 s between calls (`MIN_GAP`) and 20 s after the
  first reason (`COALESCE`); one call in flight across islands. Without a credential, or with Background Tasks ▸ Island
  Agent off, a due island is looked at again after 10 min (`DEFER`).
- Local calls use a 20-second minimum gap, an 8-second coalescing delay and a 2-minute heartbeat.

Fields a job island carries (`sent`, `goal`, parts) and when it leaves: [islands-capabilities.md](islands-capabilities.md).

## Check it

- `cargo test -p app islands::` (proposals, the sweep, the guarantee, legacy list preservation, responses, binding, stages).
- `cargo test -p app island_agent`.
- `cargo test -p islands onesys` (what the lists draw from their files).
- `cargo test -p app islands::helpers` and `cargo test -p app islands::journal` (helper states, the islands journal).

## See also

- [goals.md](goals.md): the remaining goal and evidence helpers.
- [islands-capabilities.md](islands-capabilities.md): what an island shows, job island fields, leaving rules.
- [mcp.md](mcp.md): the `plan_edit` tool.
- [viewer.md](viewer.md): the viewer and the report bridge.
- [background-call.md](background-call.md): the call path the jobs share.
- [settings.md](settings.md): Background Tasks settings.
- [../islands/README.md](../islands/README.md): the islands helper and its file format.
- [../islands/docs/island-style.md](../islands/docs/island-style.md): how item text is written.
