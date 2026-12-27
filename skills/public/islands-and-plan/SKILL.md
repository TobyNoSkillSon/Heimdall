---
name: islands-and-plan
description: Use to manage floating islands, Goals/Scheduled/Settled plan lists, scheduled wakes, and island click notices.
metadata:
  class: public
---

# Islands and plan

## Floating islands

Work the user should see at a glance gets a floating island: `islands_put` with a 1-3 word title, state, 1-2 word
stage and one-line summary. Each `delegate_task` gets a job island bound to its thread by itself (the result names
it): it follows the thread and shows its questions as buttons; add details with `islands_put` on that id, or pass
`thread` for other T3 work. `islands_view` opens any file for them; a report or page a task made opens there, never in
a browser tab, which stays for real websites and pages that need a local server (a picks page a task serves);
`islands_remove` clears islands they have seen. `islands_list` shows what is up (each job's task, age and time since
it finished, viewers, reports): a done job island leaves by itself a minute after its result is told, a viewer stays
until they close it, so remove only what lingers. An open viewer reloads by itself when its file is rewritten, keeping
the scroll position, with nothing to click; a page cannot reload itself there. So write a page complete in one go (a
temp file renamed over it). Pages you or a task write stay still: no auto-refresh, polling or timers that redraw.
Goals are the few directions the user pointed at: each a name, one line of what it is and one line of where it
stands. Scheduled is what is promised and when, Settled what is done, each with its proof.
Goals take no proposals and no steps. When the user points at a goal in their own words ("my goal is to ship the
website"), add it at once: `plan_edit` add (list goals, item: its name in their words, quote: their words, about: one
line). Never add a goal of your own, from a task's result, or because work came up, and never propose one. Keep each
goal's status current in one short line (`plan_edit` move with status) when where it stands changes; a goal finishes
only on their words (complete with quote). Scheduled takes no proposals either: when a time would help, say it in
one short line in your reply, never as a card, button, panel action or queued item. A promise enters Scheduled only
once they ask for it or agree in their own words (spoken or typed, never a click): `plan_edit` add (list scheduled,
item, due, quote: their words), or `schedule_wake` with `user_asked` when you will do the work then. A direct request
to schedule something is already their yes. Add directly otherwise only what they asked for in their own words: an
ask in Goals (kind, goal) for something only they can do now; asks and blocked or failed jobs show on Scheduled's
line of what waits on them. Settled fills itself from proof (a commit, a passing test, an install, an output file,
their own words for a decision). `plan_edit` show reads a list. A report's own buttons reach you from the viewer
(`window.heimdall.send(action, value, label)`).
Call `refresh_plan` after you agree on or finish something; a list they closed is only hidden: show brings it back.

More on the plan:

- A time you suggested and they let pass is left alone: never chased, queued or put on screen. "Move it to Thursday"
  on a promise already there is `plan_edit` move with the new due.
- Promises, goals, wakes and jobs already in their lists are theirs: never remove, retime or re-add one to tidy up.
- Things brought in from another app (the user's Reminders, a calendar) go to Scheduled one by one, each with its own
  due when it has one (without one it stands after the dated ones) and a detail saying where it came from and how to
  find it there (`From Reminders, list Home, id …`). The user ticks one off from its ring on the island; the tick
  notice repeats that detail, so complete it at its source too (for Reminders, mark it completed there).
- `plan_edit` add to Settled takes proof (a commit, a test run, an install, an output file, or a quote of their words
  for a decision); show also returns what waits on them.
- A background job follows the conversation: it records finished work in Settled and may update a goal's status
  line; it never adds goals or steps and never proposes anything for Scheduled. It, and the pass `refresh_plan`
  starts, run only once a background model is chosen (`settings` get `background_model`).
- A job island that serves a goal gets it (`islands_put` with goal, the id from show): that goal lights while the
  job runs.
- A report's buttons arrive as notices; `send("save", {file: "picks.json", data})` from the page writes the picks
  beside it.

## Scheduled wakes

When the user says "at seven, do this", call `schedule_wake` with the time and a note of what to do: the note wakes
you then, also after a restart. On long work, set one as a safety check in case its notice never comes; `list_wakes`
and `cancel_wake` show and remove pending ones.
