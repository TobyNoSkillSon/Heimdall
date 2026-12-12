# Embedding v2: the conductor's controls

Embedding scheme v2 embeds each thing once: one vector per settled screen stretch (`screen_span`), per fixed piece of
audio while audio is present (`audio_chunk`), per spoken line or long-line piece (`line_text`) and per command
(`command_text`), in its own tables beside the archive. The design and the user's binding decisions are in
`lab/embedding-map-1207/SPEC.md`; the night order is its §6. This page is how the night pass drives it in the running
app, without a restart.

v2 is dark until `T_cut` is recorded: with no `embedding_v2` block in settings.json and no `T_cut` stored, the app runs
today's path unchanged and v2 writes nothing (no rows, no files).

## How it is driven

The app watches `<data>/settings.json` and applies a change live (`live_loop::reload_settings` →
`Pipeline::apply_settings`). The block is handed to the embedding thread (`embeddings::publish_v2`), which applies it
with `heimdall_archive::embed_v2::control::apply` through the app's archive writer and runs any new op there, inside the
app, with its one embedding worker. Everything the block asks for is answered in the status file
`<data>/archive/embedding-v2/status.json`; a refusal is never a settings error (the menu shows nothing).

Only the shape of the block is validated with the settings (an `op.id` over 256 characters, `params` not an object):
a bad shape makes the app keep its last good settings, with the "settings.json is invalid" pill.

## The settings block

```json
{
  "embedding_v2": {
    "allow_file_media": false,
    "params": { "chunk_ns": 20000000000, "detector": "grid" },
    "params_file": "/abs/path/lab/embedding-v2-night/2026-12-08/params.json",
    "op": { "id": "a4-1", "name": "evidence_set", "dry_run": true, "expected": 173104,
            "backup": "/abs/path/archive-backup-2026-12-08/heimdall.sqlite", "questions": "/abs/path/questions.json" }
  }
}
```

Every key is optional; a missing key takes its default. Unknown keys are kept in the file (the app rewrites
settings.json from its own copy of the block) and ignored.

| key | default | meaning |
|---|---|---|
| `on` | — | Obsolete since 9 Dec, when v2 became the only search index. With no stored `T_cut` any block, or none, makes the hard cut (A8) at the moment of apply once the media gate holds; a dark archive with no block flips by itself. `false` with a stored `T_cut` is refused: there is no old index to go back to. |
| `allow_file_media` | false | Lets the flip happen while the embedder adapter sends media through temporary files. Without it the flip refuses until the in-memory media path is installed (SPEC §0 gate). The backfill refuses on the file path regardless. |
| `search_all_v2` | — | Obsolete since 9 Dec: meaning search reads v2 alone, with or without `T_cut`. Accepted and ignored. |
| `params` | none | Overrides of `embed_v2::Params` by its field names (below). The whole set is validated; an invalid set is rejected, the previous set stays in force, and the error is in `steps.apply.errors`. Applied over the defaults each time (not cumulative). |
| `params_file` | none | Absolute path of the night check's params file, mapped onto the same names (below). `params` wins on a clash. |
| `op` | none | One night op. Runs once per `id`: an op whose `id` equals the last accepted one (`embed_v2_state` key `last_op_id`) is ignored, except that an unfinished `project` or `backfill` (its `steps.<name>` names that id as `running` or `waiting`) resumes after a restart while v2 is on. To run again, or to resume any other op after the app stopped, write the op with a new `id`. |
| `op.id` | — | Any unique string (use the step and a counter: `a6-dry-1`). |
| `op.name` | — | `evidence_set`, `cleanup`, `delete_copies`, `project`, `backfill`, `verify`, `delete_old`, `reclaim` or `status`. An unknown name is refused (`steps.<name>.state = "refused"`). |
| `op.dry_run` | true | `cleanup`, `delete_copies`, `delete_old`: true counts and deletes nothing. A real run needs `"dry_run": false`. |
| `op.expected` | none | `cleanup`: the dry run's count. A real cleanup refuses without it; the cleanup stops at the first batch that drifts over 1%. |
| `op.backup` | none | `verify`: the A3 backup's `heimdall.sqlite` (opened read-only and immutable). Never the live index. |
| `op.questions` | none | `verify`: the questions file. |

### Parameter names

`params` takes `Params` field names exactly: `chunk_ns`, `chunk_tail_min_ns`, `presence_min_ns`, `word_gap_split_ns`,
`cap_deadline_ns`, `watermark_persist_ns`, `sound_only`, `mic_gate`, `mic_gate_dbfs`, `mic_gate_over_floor_db`,
`mic_gate_min_ns`, `mic_gate_frame_share`, `mic_gate_hour_cap`, `mic_bleed_share`, `line_min_words`,
`line_min_letters`, `line_piece_max_ns`, `line_piece_min_ns`, `line_piece_chars`, `line_tail_min_ns`, `detector`
(`grid` | `and` | `or`), `grid_fraction`, `dhash_bits`, `settle_ns`, `motion_min_gap_ns`, `motion_rule` (`cap` |
`vector` | `periodic`, below), `motion_probe_ns`, `reanchor_ns`, `fold_cosine`,
`reuse_window`, `reuse_dhash_bits`, `reuse_grid_fraction`, `anchors_held`, `anchors_held_bytes`, `jump_cut_ns`,
`worded_candidates_lines`, `worded_candidates_chunks`, `screen_candidates`, `sound_candidates`, `screens_returned`,
`sounds_returned`, `worded_floor`, `worded_floor_gap`, `rerank_keep`, `screen_floor`, `sound_floor`. Unknown names
reject the set.

`params_file` reads the night check's `params.json` (written by `lab/embedding-v2-night/<date>/make_params.py`). Only
its top-level tunables are read; its diagnostics (`verifications`, `titles_result`, `failed`, ...) never are, because
their nested `mode`/`D` values are replay rows, not the pick. A null leaves the default. Ignored top-level keys are
listed in `steps.apply.unknown_param_keys`. If the file's `gate` is not `"pass"`, the `T_cut` flip is refused
(`errors` says "night check failed"); parameters still apply.

| night check key | becomes |
|---|---|
| any `Params` field name | itself |
| `chunk_s` (seconds) | `chunk_ns` |
| `detector_mode` (`grid` / `and` / `or`) | `detector` |
| `dhash_D` | `dhash_bits` |
| `reuse_thresholds.dhash_max_bits` | `reuse_dhash_bits` |
| `reuse_thresholds.grid_changed_cells_under_pct` (percent) | `reuse_grid_fraction` (÷ 100) |
| `screen_floor`, `sound_floor` | themselves |
| `sound_only_on`, `mic_gate_on` | `sound_only`, `mic_gate` |

So the conductor either copies the night check's chosen values into `params` by the names above, or points
`params_file` at `lab/embedding-v2-night/2026-12-08/params.json` and reads `steps.apply.params_in_force` and
`unknown_param_keys` to confirm what landed.

## The status file

`<data>/archive/embedding-v2/status.json`, rewritten atomically:

```json
{
  "updated_wall_ns": 1796000000000000000,
  "t_cut_wall_ns": 1796000000000000000,
  "steps": {
    "apply":  { "state": "done|refused", "t_cut_wall_ns": 0, "flipped_on": false, "rolled_back": false,
                "search_all_v2": false, "params": {}, "params_in_force": {}, "unknown_param_keys": [],
                "errors": [], "pending_op": "a4-1", "updated_wall_ns": 0 },
    "<op name>": { "op_id": "a4-1", "state": "running|done|failed|refused", "started_wall_ns": 0,
                   "updated_wall_ns": 0, "stats": {}, "error": null, "dry_run": true },
    "live":   { "state": "running", "updated_wall_ns": 0, "last_tick": { "project": {}, "burst": {} },
                "vectors_replaced": 0 },
    "status": { "op_id": "s-1", "state": "done", "stats": { ... counts ... } }
  }
}
```

- `steps.apply` is written on every apply of a present block. `state = "refused"` means at least one request was
  refused; `errors` says which (the rest of the block still applied).
- An op is done when `steps.<name>.op_id` is the id you wrote and `state` is `done`. `running` means it is between
  slices (each slice runs at most 5 s, then live work and queries get the worker); `waiting` means its last slice
  found nothing to do yet (items in backoff, a reuse source not committed, a worker outage) and it retries at the
  normal 5 s tick (30 s after an outage); an unchanged `running`/`waiting` op rewrites the file at most once a minute; `failed` carries `error`; `refused`
  means it did not start (the reason is in `error`). Stats accumulate across slices of one op id.
- `steps.live` is written at most once a minute and only when a live tick did something.
- The `status` op's `stats`: `items` and `vectors` per kind, `open_items`, `queue` (`due`, `waiting`, `retired`),
  `old_chunk_embeddings`, `t_cut_wall_ns`, `search_all_v2`, `verified`, `verified_for_t_cut`, `evidence_set`,
  `last_op_id`, `vectors_replaced` (since launch; must stay 0 except the one allowed words re-embed), `params`.

## The night procedure (SPEC §6), in order

Before every step: the Mac on AC (`pmset -g batt`), swap not growing, the user asleep, Heimdall untouched. Write the
settings JSON (merge the block into the existing settings.json; never drop other keys), then poll the status file
every few seconds until the step's done field shows. Each op below needs a new `id`; the other keys of the block stay
as they are (keep `on`, `search_all_v2`, `params` in every write).

### Night A (after the install, with the GO INSTALL)

1. **A4 evidence-named set.** `{"op":{"id":"a4-1","name":"evidence_set"}}`. Done: `steps.evidence_set.state = "done"`
   and the `status` op shows `evidence_set.complete = true`. Stop rule: not complete → skip A6 (it frees under 0.5 GB).
2. **A6 cleanup, dry run.** `{"op":{"id":"a6-dry-1","name":"cleanup","dry_run":true}}`. Done: `state = "done"`; read
   the candidate count from `steps.cleanup.stats` (expect ≈173,104).
3. **A6 cleanup, real.** `{"op":{"id":"a6-1","name":"cleanup","dry_run":false,"expected":<dry-run count>}}`. Done:
   `state = "done"`; check deleted within 1% of `expected`, zero non-768 rows deleted, a sample TTS note's vectors
   still resolve. Stop rule: `failed`/`refused` or drift → stop, report.
4. **Delete the two unused copies.** `{"op":{"id":"copies-dry-1","name":"delete_copies","dry_run":true}}`, check
   `stats.files` names only `a24cb2e2e641d6b8.hvx` and `daf818c923fede9f.hvx` and neither is in
   `stats.current_key_files`, then `{"op":{"id":"copies-1","name":"delete_copies","dry_run":false}}`. Done:
   `state = "done"`, `stats.freed_bytes` reported.
5. **A7 media check** is the conductor's (10 minutes, zero new Heimdall files in `$TMPDIR`). Stop rule: any temp file →
   v2 stays off.
6. **A8 `T_cut`.** `{"on":true}` (add `"allow_file_media":true` only if the user's decision allows the file path).
   Done: `steps.apply.flipped_on = true` and `t_cut_wall_ns` set. Verify on the live app: one spoken line gives one v2
   vector and no old vector (`status` op: `vectors.line_text` +1, `old_chunk_embeddings` unchanged); old passes idle.
   Refused (`errors` names the media gate) → v2 stays off; report.

### Night B (or the rest of Night A with ≥ 3 hours left)

7. **B1 projection.** `{"on":true,"op":{"id":"b1-1","name":"project"}}`. Done: `steps.project.state = "done"`;
   `stats` counts near spans ≈91,000, chunks ≈109,600, lines ≈80,000, pieces ≈12,000 (within 10%). The op yields to
   live work every 5 s; it resumes by itself while the app runs, and after a restart under the same id while v2 stays
   on (projection replays are no-ops).
8. **B2 backfill.** `{"on":true,"op":{"id":"b2-1","name":"backfill"}}`. Done: `state = "done"`, `stats.queued_left`
   0 (retired items aside), `stats.vectors_replaced` 0. An unfinished backfill resumes after a restart under the same
   id while v2 stays on. Refused on the file media path (`error`). Stop rule: swap
   growth over 0.5 GB or a temp file → stop the op (below) and report.
9. **B3 verify.** `{"on":true,"op":{"id":"b3-1","name":"verify","backup":"<A3 backup heimdall.sqlite>","questions":"<questions.json>"}}`.
   Done: `steps.verify.state = "done"`; `stats.pass` true and `stats.t_cut_wall_ns` equal to `T_cut`. The result is
   stored as the verified marker. Stop rule: `pass` false → search stays split, old vectors untouched; report.
10. **B4 switch.** Gone (9 Dec): search reads v2 alone in every build from `day1208/embed` after da1ff3bc.
11. **B5 delete old search vectors, dry run.** `{"op":{"id":"b5-dry-1","name":"delete_old","dry_run":true}}`.
    Done: `state = "done"`; read the counts.
12. **B5 real** (only after the user's yes on a card). `{"op":{"id":"b5-1","name":"delete_old","dry_run":false}}`. Refused
    unless `T_cut` is set and the evidence-named set (A4) is complete; the verify pass and the switch are no longer
    required. A refusal ends the op (`state = "refused"`, the reason in `error`). Done: `state = "done"`; no `embed_vectors` blob
    deleted, zero non-768 deleted, a TTS note's vectors still resolve, disk freed reported. The backup stays.
13. **Reclaim** (9 Dec). `{"op":{"id":"r-1","name":"reclaim"}}` gives the index's free pages back to the disk on the
    app's writer, `RECLAIM_PAGES` per job, pausing for live work like every op and resuming under the same id after a restart. Deletes nothing; a file not in incremental mode fails the op. Done: `state = "done"`,
    `stats.free_pages_left = 0`, `stats.bytes_freed` the space returned. The CLI's `compact` cannot do this while the
    app runs (the app holds the compactor lock).

`{"op":{"id":"s-N","name":"status"}}` writes the counts at any point.

**Stopping an op.** A new op replaces the one running: to stop any op (B1, B2, B5 in particular), write
`{"op":{"id":"stop-N","name":"status"}}` with a new id. The stopped op's `steps.<name>.state` stays `running` with its
last stats; resume it later with a new id (every op is resumable: projection and backfill replay as no-ops, cleanup
re-checks every candidate). `{"on":false}` also drops a pending op. Restarting the app does not stop an unfinished
projection or backfill: it resumes under its id while the block still names it (8 Dec); any other op stops with the
app and runs again only under a new id.

## Rollback

- **Before B5:** `{"on":false}`. `T_cut` and the search switch are cleared at once, search answers from the old index,
  and the app's old embedder passes resume on the next turn (they embed whatever old chunks are missing). v2 tables
  stay (derived data; they can be dropped at any time). A later `{"on":true}` records a new `T_cut` and needs a new
  verify. Gap: between `T_cut` and the rollback the old projection wrote only text/utterance and text/command rows
  (no speech_audio, turns, moments, other_audio or screen states); those stretches stay searchable by their lines in
  the old index and by v2 items only.
- **After B5:** copy the old `chunk_embeddings` rows and their vectors back from the A3 backup (embedding tables only),
  then `{"on":false}`. This copy is the conductor's; control has no op for it.

## What happens at the cut (SPEC §4 "Cutover seam")

At the flip, inside one writer transaction: `T_cut` is stored and the old side's open screen states are closed where
they end. From then on the old projection writes no moments, turns, speech_audio, other_audio or screen-state chunks
for anything starting at or after `T_cut` (a sound bucket or screen state crossing it ends at it); text/utterance and
text/command rows and `video_screen_events` keep being written; content before `T_cut` keeps projecting as today. The
app's embedding thread stops both old passes and runs the v2 live tick every 5 s (projection, then a warm burst), with
search queries and Arsenal's yield still winning turns. Known limit: an old chunk from before `T_cut` whose content
changes after it (a speaker renamed, a late final) loses its old vector until rollback or B5; v2's history covers it
after B1/B2.

Code: `crates/archive/src/embed_v2/control.rs`, the seam guards `timeline::v2_cut`/`v2_owns` in
`crates/archive/src/timeline.rs` and `screen_timeline.rs`, the thread in `crates/app/src/embeddings.rs`, the block in
`crates/app/src/settings.rs` (`EmbeddingV2`). Tests: `crates/archive/tests/embed_v2_control.rs`.

## Screen spans during continuous motion (`motion_rule`)

The night check of 8 Dec failed the detector gate, but its replay modelled a rule other than the one built: it
compared decoded 1 Hz frames with the span's anchor, while the cutter takes today's recorded screen events
(`video_screen_events`, a detector that re-baselines on every change) as its candidates. The day re-run of 8 Dec
(`lab/embedding-v2-day/2026-12-08`, `n2_detector_impl.py`) replays the code path itself: events → `SpanCutter` →
fold → reuse. Under `cap` it misses 6.3% of 7 Dec screen time (limit 4.02%): about 2 hours a day sit in stretches
where the picture changes in a small area without the detector firing (a chat, a video in a corner), and the old
scheme re-embedded those every 45 s while `cap` never looks again. The rules:

- `cap` (the SPEC as written): one span per `motion_min_gap_ns` of unsettled motion.
- `vector`: during unsettled motion the candidate in hand opens a span every `motion_probe_ns`; its embedding then
  decides through the fold (cosine ≥ `fold_cosine` to the open span in the same app merges it).
- `periodic` (**default since the day re-run**): as `vector`, and any open span re-anchors on the next recorded frame
  once it is `reanchor_ns` old, changed or not; the fold merges unchanged pictures.

Defaults: `periodic`, `motion_probe_ns` 5 s, `reanchor_ns` 60 s, reuse at `reuse_dhash_bits` 6 and
`reuse_grid_fraction` 0.10: 3.65% missed at 2,253 model calls on 7 Dec (ceiling 2,726), and within each day's limit
(the vector rule + 2 points) on 4, 5 and 6 Dec. Calls on those days are 3,300–4,500 without reuse, over the SPEC's
2,726 estimate, as the SPEC's own `cap` rule is (3,100–4,200); today's old scheme embeds 6,300–9,800 states a day.

Set it like any parameter: `"params": {"motion_rule": "vector", "motion_probe_ns": 5000000000}`.

## Floors (search)

The best screen and the best sound always come back, marked `weak` under `screen_floor` / `sound_floor` (defaults:
the night check's 90th percentiles, 0.7656 and 0.7394); the rest of each list stops at its floor. Raw cosine does not
separate a picture or sound question from a spoken one: the user's own screen search "dark chapel with green light in a
cemetery at night" found its right answer at 0.740, and a floor relative to the worded best fails the same way
(`n2_floors2.py`). A floor marks, it never hides.

## Health

With `T_cut` set the old passes stop and their error rows no longer drive the menu: search health is v2's. An outage
reads by its cause (a memory pause as "paused while memory is low" and the no-memory state, a full disk as the disk, a
worker that does not answer as the search model); a live tick that fails counts as an outage; items v2 retires never
show. An input that cannot be built (`queue::INPUT_FAULT`) is the item's fault: it counts attempts and retires instead
of stopping every burst.

A live burst holds the worker at most 5 s and stops between batches for a waiting query or Arsenal's request for room.
Frames whose model size is not a fixed point of the size rule (ultrawide, 2560×1080 → 1200×480 → 1248×480) are
resized a second time, as the worker resized the file path's PNG.

## Status (8 Dec 2026, day re-run, branch `day1208/embed`)

The day re-run of the night check passed (`lab/embedding-v2-day/2026-12-08/params.json`, gate `pass`): parity
redesigned (runtime against runtime on identical inputs; stored vectors only where the input rebuilds exactly), the
detector as implemented with `periodic`, floors that mark, mic gate on, sound-only on. Merged with lanes media and vad
(the app sends v2 media in memory: `source::MemoryMediaAdapter`).

Remains:
- Merge with lane "vad": implement `embed_v2::presence::Presence` over the new VAD blocks; live presence today is
  the history rule (words plus app sound), and the live mic gate is not wired.
- Nothing has run against a real archive: B1 counts, backfill speed, real HEVC/audio decode, the evidence scan on
  real payloads and the search copy at full size are unmeasured.
- The v2 search copy rebuilds in full at 20,000 changes (no append-only segment files yet).
- Known limits: two foldable candidates in one batch do not fold into each other; a revised utterance can leave a
  second text vector for the same words; lines without word timings get no line item.
