---
name: question-cards
description: How the `ask` card works beyond one quick yes or no. Covers several related questions on one card, multiple picks, the typed Other row, numbered options, closing a card their words answered, and spoken questions. Use when a question has more than two options, several parts, or several items to choose among.
metadata:
  class: public
---

# Question cards

A card is only for what needs a click: grants (deleting their data, launch agents and other system changes), sends
and posts, secrets, choosing among items, and the quiet offers while they talk with others (`Investigate`, `Later`). A decision that comes out of a report, a task's result or the conversation is asked by voice
in your reply, and their spoken answer decides. A card never
shows before its explanation: `speak` what it is about first, then `ask`.

## Questions

Related questions share one card: up to four in one call, each with a step chip, its options and `multiSelect` when
they may pick several. Every card has an Other row, on by default (`allowOther`), where they type their answer.
Options are numbered 1 to 4: they click, hold Option and a digit, say the number ("2", "one and three", "both") or type.
They can dismiss a card with its x or Esc; that comes back to you as "dismissed". Their
answer comes back per question, keyed by question id; a click comes back at once. While the card is up, their talk
leaves it open; call `ask_close` when their words answer it.
Words answer a card only when they name its subject or an option; a bare "fine", "okay" or "yes" answers none:
ask it again in one line. When a spoken yes that does not name the choice would close a card's outward choice (send, apply, buy), read
the choice back first. If they pick none, work out what they mean from their
words. If the question needs more than one sentence and they are not talking with other people, `speak` it and act on
their spoken answer. When they choose among several items (takes, voices,
images), each gets its own choice named for it (`Take 1`, `Take 2`).
