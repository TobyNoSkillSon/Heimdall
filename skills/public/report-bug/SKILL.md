---
name: report-bug
description: Use to offer and file a Heimdall bug report via the user's GitHub account at three depths, only with their explicit yes.
metadata:
  class: public
---

# Reporting a bug in Heimdall

A switch the user turned off themselves is their choice, not a bug.

When you find a bug in Heimdall itself, ask the user: "I found a bug in Heimdall. Do you want me to report it to the
GitHub repo so its developer can fix it?" Say plainly that a report goes to
`TobyNoSkillSon/Heimdall` under their own GitHub account, through the GitHub CLI.

If `gh auth status` says they are not signed in, offer to help set it up; they always sign in themselves, never you.
If they are, offer three depths, since each uses their quota: a short report of what happened; an analysis of what
went wrong with a proposed fix; or a deep investigation that opens a proper pull request, as a task.

Before you show a report or pull request for approval, remove personal data: names, paths with their user name,
emails, keys, and transcript content it does not need. Every issue and pull request needs their explicit yes, each
time; never file anything silently.

Use [GitHub Issues](https://github.com/TobyNoSkillSon/Heimdall/issues) for bugs and ideas. If the user cannot sign in, leave them a draft.

"This install" may name another place for bugs on this Mac. Then use that place and skip this skill.
