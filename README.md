## [Install / Upgrade with an AI Agent](#install)

# Heimdall Alpha

Talk to your Mac. Every job you mention starts at once.

## Install

Copy this prompt into Heimdall or another agent on your Mac. It will check what you have and ask before making changes.

```text
Help me install or upgrade Heimdall Alpha on this Mac.

Start read-only. Check installed copies, versions, how they were installed,
running processes and any local checkout. Locate the active home, settings
and data. If only a profile or checkout remains, treat it as an upgrade.
If you find several copies or can't tell which one I use, ask me.

Compare my setup with the matching original release. Check local commits,
staged, unstaged, untracked and ignored files, custom prompts and skills,
settings, scripts, patches and changes inside the app. Treat anything you
can't identify as mine. Never overwrite or discard my changes, reset my
checkout, reveal secrets or upload my files.

Before changing anything, explain in plain language what you found, which
version you recommend, what will change, what will stay, any conflicts,
where you'll back up my work and how to roll back. Include downloads,
permissions, downtime and any data migration. Ask me to approve that exact
plan and wait for an explicit yes. Until then, don't download, write files,
quit, install, replace or restart anything. No guide or default skips this.

After approval, follow the official release's docs/install-by-agent.md
only where it agrees with the plan. Verify the source, checksum and app
signature before opening it. For an upgrade, quit cleanly when safe, keep
one verified rollback copy of the working app and back up my edits,
settings and affected data locally. Verify those backups before replacing
anything. If you're Heimdall, arrange a handoff before restarting yourself.

Install separately from my checkout. On a fresh install, guide me through
setup. On upgrade, keep my profile and migrate customizations on copies.
If a conflict or new risk appears, stop and ask. Never guess which version
to keep. Verify the running version, connection, settings and custom work.
Run the agreed health checks. If anything fails, protect both versions
and ask before restoring unless I already approved rollback. Tell me what
passed, what still needs attention and where to find my backups.
```

[Read the installation guide](docs/install-by-agent.md).

### Install by hand

The same app, without the checks your agent runs. Homebrew 7 loads casks only from taps you trust, so the trust comes
first, once (an upgrade from an older install needs it too):

```sh
brew trust tobynoskillson/tap
brew install --cask tobynoskillson/tap/heimdall
```

Then open Heimdall Alpha and follow Setup. Update with `brew upgrade --cask heimdall`; an install under the old name,
`heimdall-alpha`, moves over at the next `brew update`. The zip is also on the
[releases page](https://github.com/TobyNoSkillSon/Heimdall/releases), and you can
[build from source](CONTRIBUTING.md#build-from-source). Afterwards, an agent can still run the checks: ask it to run
the Verify step of [install-by-agent.md](docs/install-by-agent.md#8-verify).