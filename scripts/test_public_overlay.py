#!/usr/bin/env python3
"""public_overlay.py puts the public install guide and Install sections on an exported tree, idempotently, and
--check refuses a tree without them. Tiny trees in a temp folder, plus this repository's own overlay."""
import contextlib, importlib.util, io, json, tempfile
from pathlib import Path

spec = importlib.util.spec_from_file_location('po', Path(__file__).with_name('public_overlay.py'))
po = importlib.util.module_from_spec(spec); spec.loader.exec_module(po)

README = """<p align="center">
  <a href="#install-the-alpha"><img src="docs/images/download.svg" alt="Download"></a>
</p>

## What you need

- A Mac.

## Install the alpha

```sh
## not a heading: inside a fence
brew install --cask old/tap/heimdall-alpha
```

Old words.

## Privacy, read this first

Stays.

## Build and install

Stays too.
"""
DOCS = """# Docs

## Heimdall T3

Give it [install-by-agent.md](install-by-agent.md). Moving: [t3native/one-folder.md](t3native/one-folder.md)

## Everything else

- A page.
"""
GUIDE = "# Install Heimdall T3 by agent\n\nCopy from the old Mac with scripts/move_heimdall.sh.\n"


def quiet(argv):
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()) as err:
        code = po.main(argv)
    return code, err.getvalue()


def tree_at(root):
    (root / 'docs').mkdir(parents=True)
    (root / 'README.md').write_text(README)
    (root / 'docs/README.md').write_text(DOCS)
    (root / 'docs/install-by-agent.md').write_text(GUIDE)
    return root


def source_at(root):
    (root / 'docs').mkdir(parents=True)
    (root / 'docs/install-by-agent.md').write_text('# Install Heimdall by agent\n\nThe public steps.\n')
    (root / 'README-install.md').write_text('## Install\n\nPaste this into your agent.\n\n### With Homebrew\n\nbrew install x\n')
    (root / 'docs-README-install.md').write_text('## Install\n\nGive it [install-by-agent.md](install-by-agent.md).\n')
    (root / 'overlay.json').write_text(json.dumps({
        'files': {'docs/install-by-agent.md': 'docs/install-by-agent.md'},
        'sections': [{'file': 'README.md', 'headings': ['## Install the alpha', '## Install'], 'with': 'README-install.md'},
                     {'file': 'docs/README.md', 'headings': ['## Heimdall T3', '## Install'], 'with': 'docs-README-install.md'}],
        'replace': [{'file': 'README.md', 'old': 'href="#install-the-alpha"', 'new': 'href="#install"'}],
        'absent': [{'file': 'docs/install-by-agent.md', 'text': ['Heimdall T3', 'move_heimdall.sh']},
                   {'file': 'README.md', 'text': ['#install-the-alpha']}],
    }))
    return root


# A section ends at the next level-2 heading; "## " inside a fence and "### " never end or start one.
text = po.replace_section(README, ['## Install the alpha'], '## Install\n\nNew.\n')
assert '## Install\n\nNew.\n\n## Privacy, read this first' in text, text
assert 'Old words' not in text and 'not a heading' not in text and 'Stays.' in text and 'Stays too.' in text
assert text.startswith('<p align="center">') and '## What you need\n\n- A Mac.\n\n## Install\n' in text
try:
    po.replace_section('## Other\n\nx\n', ['## Install'], '## Install\n')
    raise AssertionError('a missing section must fail')
except ValueError as e:
    assert 'no section headed' in str(e)
# "## Install" never matches "## Build and install": the whole line is compared.
assert '## Build and install\n\nX.' in po.replace_section('## Install\n\nA.\n\n## Build and install\n\nX.\n', ['## Install'], '## Install\n\nB.\n')
# The last section runs to the end of the file.
assert po.replace_section('# T\n\n## Install the alpha\n\nOld.\n', ['## Install the alpha'], '## Install\n\nNew.\n') == '# T\n\n## Install\n\nNew.'

with tempfile.TemporaryDirectory() as t:
    tree, source = tree_at(Path(t) / 'tree'), source_at(Path(t) / 'overlay')
    args = ['--tree', str(tree), '--source', str(source)]
    # An export straight from the port is refused by --check: it still carries the personal guide.
    code, err = quiet(args + ['--check'])
    assert code == 1 and 'docs/install-by-agent.md: the overlay is not applied' in err and "still says 'Heimdall T3'" in err, err
    # Applied: the public guide, both Install sections and the badge's anchor; the rest untouched.
    assert quiet(args) == (0, '')
    readme = (tree / 'README.md').read_text()
    assert 'href="#install"' in readme and '#install-the-alpha' not in readme and 'Paste this into your agent.' in readme
    assert '### With Homebrew' in readme and 'Old words' not in readme and '## Privacy, read this first\n\nStays.' in readme
    docs = (tree / 'docs/README.md').read_text()
    assert '## Heimdall T3' not in docs and 't3native/' not in docs and '## Everything else\n\n- A page.' in docs
    assert (tree / 'docs/install-by-agent.md').read_text() == '# Install Heimdall by agent\n\nThe public steps.\n'
    assert quiet(args + ['--check']) == (0, '')
    # Idempotent: a second run changes nothing.
    before = {p: (tree / p).read_text() for p in ['README.md', 'docs/README.md', 'docs/install-by-agent.md']}
    assert quiet(args) == (0, '')
    assert before == {p: (tree / p).read_text() for p in before}
    # A tree whose README lost its install section altogether fails loudly, never silently skips.
    (tree / 'README.md').write_text('# Heimdall\n\n## Privacy\n\nx\n')
    code, err = quiet(args)
    assert code == 1 and 'README.md: no section headed' in err, err

# This repository's own overlay: its files exist, and its guide is the public one, not Heimdall T3's.
real = po.DEFAULT_SOURCE
spec_real = po.load(real)
for rel in list(spec_real['files'].values()) + [s['with'] for s in spec_real['sections']]:
    assert (real / rel).is_file(), rel
guide = (real / 'docs/install-by-agent.md').read_text()
assert 'Heimdall Alpha.app' in guide and 'com.tobynoskillson.heimdall' in guide
assert po.leftovers({'docs/install-by-agent.md': guide}, spec_real) == []
assert (real / 'README-install.md').read_text().startswith('## Install\n') and '<!--' not in (real / 'README-install.md').read_text()
assert (real / 'docs-README-install.md').read_text().startswith('## Install\n')

# ---- night1206 install (bug note 2026-12-06T13-26-58 point 4): every command the guide names exists in the code ----
# The parser: words of a "$H" or "$E" command up to a pipe, `;`, `&&`, `)`, a backtick or a comment; quoted words and
# variables are values; a backslash continues the line.
cmds = po.commands('Run `"$H" setup --verify --ask --json`, then "$E" harness check | head; "$H" --schedule-wake --in 5 \\\n'
                   '  --message "hi there" --id "x-$(date)" # --not-this\n"$H" setup --t3 connect && "$E" call look \'{}\'')
assert cmds == [('H', ['setup', '--verify', '--ask', '--json']), ('E', ['harness', 'check']),
                ('H', ['--schedule-wake', '--in', '5', '--message', '--id']), ('H', ['setup', '--t3', 'connect']),
                ('E', ['call', 'look'])], cmds
with tempfile.TemporaryDirectory() as t:
    code = Path(t)
    (code / 'crates/app/src').mkdir(parents=True)
    (code / 'crates/agent/src').mkdir(parents=True)
    (code / 'crates/emergency-cli/src').mkdir(parents=True)
    (code / 'crates/update/src').mkdir(parents=True)
    (code / 'crates/app/src/main.rs').write_text('if a == Some("setup") {} if b == Some("--schedule-wake") {}')
    (code / 'crates/app/src/setup_cli.rs').write_text('match f { "--verify" => 1, "--json" => 2, "--t3" => 3, _ => 0 }')
    (code / 'crates/agent/src/wakes.rs').write_text('"--in" => 1, "--message" => 2, "--id" => 3,')
    (code / 'crates/emergency-cli/src/lib.rs').write_text('Some("check") | Some("apply") if args[0] == "harness" || args[0] == "call"')
    # A flag of another binary does not count for setup's.
    (code / 'crates/update/src/bundle.rs').write_text('codesign(&["--ask"])')
    ok = '"$H" setup --verify --json\n"$H" --schedule-wake --in 5 --message "m" --id x\n"$E" harness check\n"$E" call look \'{}\''
    assert po.missing_commands(ok, code) == [], po.missing_commands(ok, code)
    bad = '"$H" setup --verify --ask\n"$H" setp --json\n"$H" --schedule-wake --every 5\n"$E" harness fix\n"$E" status'
    assert po.missing_commands(bad, code) == [
        '"$E" fix: not in the code (no "fix" under crates/emergency-cli/)',
        '"$E" status: not in the code (no "status" under crates/emergency-cli/)',
        '"$H" --schedule-wake --every: not in the code (no "--every" under crates/app/src or crates/agent/src)',
        '"$H" setp: not in the code (crates/app/src/main.rs has no "setp")',
        '"$H" setup --ask: not in the code (crates/app/src/setup_cli.rs has no "--ask")'], po.missing_commands(bad, code)
    # The check runs on an export: an applied overlay whose guide names a missing command fails, and says which.
    tree, source = tree_at(code / 'tree'), source_at(code / 'overlay')
    for d in ['crates']:
        import shutil; shutil.copytree(code / d, tree / d)
    spec_t = json.loads((source / 'overlay.json').read_text()); spec_t['commands'] = ['docs/install-by-agent.md']
    (source / 'overlay.json').write_text(json.dumps(spec_t))
    (source / 'docs/install-by-agent.md').write_text('# Install Heimdall by agent\n\n```sh\n"$H" setup --verify --ask\n```\n')
    code_, err = quiet(['--tree', str(tree), '--source', str(source)])
    assert code_ == 1 and '"$H" setup --ask: not in the code' in err, err
    code_, err = quiet(['--tree', str(tree), '--source', str(source), '--check'])
    assert code_ == 1 and '"$H" setup --ask: not in the code' in err, err
    (source / 'docs/install-by-agent.md').write_text('# Install Heimdall by agent\n\n```sh\n"$H" setup --verify\n```\n')
    assert quiet(['--tree', str(tree), '--source', str(source)]) == (0, '')
    assert quiet(['--tree', str(tree), '--source', str(source), '--check']) == (0, '')

# This repository's guide against this repository's code. The public line (pub1204, 209ac96e; shipped in 0.2.1) has
# `setup --verify [--ask]` and `setup --list-microphones`, which main does not have yet: those may be missing here and
# nothing else. On an export, `--check` holds every command to the export's own code.
PUBLIC_LINE_ONLY = {'"$H" setup --verify', '"$H" setup --ask', '"$H" setup --list-microphones'}
repo = Path(__file__).resolve().parent.parent
assert 'commands' in spec_real and 'docs/install-by-agent.md' in spec_real['commands'], spec_real
real_guide_problems = po.missing_commands(guide, repo) + po.missing_commands((real / 'README-install.md').read_text(), repo)
unexpected = [p for p in real_guide_problems if p.split(':')[0] not in PUBLIC_LINE_ONLY]
assert unexpected == [], unexpected
# The guide's commands are really parsed (a parser that finds nothing would pass the line above).
named = {(b, w[0]) for b, w in po.commands(guide) if w}
assert {('H', 'setup'), ('H', '--schedule-wake'), ('E', 'harness')} <= named, named

# The guide is an interactive installer with a bulletproof checklist (Toby, 6 Dec 13:26: "like a CLI install … very
# competent"; "no model should ever fail to install it"): the parts it must keep.
for must in ['[Y/n]', 'Just install it', 'setup --verify --ask', 'emergency/state.json', '--schedule-wake',
             'tools.log', 'decider: woke the agent', 'speech: the agent asked to speak', 'harness check',
             'brew trust tobynoskillson/tap', 'shasum -a 256 -c SHA256SUMS', 'com.tobynoskillson.heimdall',
             'A local model on this Mac', 'If your local model stalls', 'Which voice', 'Let me see your screen']:
    assert must in guide, must
# The connection file holds a token: the guide reads only its thread.
assert 'cat "$DATA/emergency/connection.json"' not in guide and 'plutil -extract thread raw -o - "$DATA/emergency/connection.json"' in guide
# The README's first instruction is the agent; installing by hand comes after it.
readme = (real / 'README-install.md').read_text()
link = "## [Install / Upgrade with an AI Agent](#install)"
landing = (repo / "README.md").read_text()
feedback = landing.split("## Feedback and pull requests\n", 1)[1].split("\n## ", 1)[0].strip()
assert feedback == "Bugs and ideas: [GitHub Issues](https://github.com/TobyNoSkillSon/Heimdall/issues)."
for public_text in (landing, (repo / "skills/public/report-bug/SKILL.md").read_text()):
    assert "api/" + "feedback" not in public_text
banner = '<p align="center">\n  <img src="docs/images/icon.png" alt="" width="88">\n</p>'
with tempfile.TemporaryDirectory() as tmp:
    tree = tree_at(Path(tmp))
    page = tree / "README.md"
    page.write_text(banner + "\n\n" + README)
    exported = po.planned(tree, real, spec_real)["README.md"]
    assert exported.startswith(link + "\n") and exported.count(link) == 1
    page.write_text(exported)
    assert po.planned(tree, real, spec_real)["README.md"] == exported
assert landing.startswith(link + "\n") and landing.count("## Install\n") == 1
landing_install = landing[landing.index("## Install\n"):]
next_h2 = landing_install.find("\n## ", len("## Install\n"))
if next_h2 != -1:
    landing_install = landing_install[:next_h2]
assert readme.split("### Install by hand")[0].rstrip() == landing_install.rstrip()
prompt = readme.split("```text\n", 1)[1].split("```", 1)[0]
assert prompt.index("Start read-only") < prompt.index("wait for an explicit yes") < prompt.index("After approval")
assert "rollback copy" in prompt and "Never overwrite or discard" in prompt
assert readme.index('### Install by hand') > readme.index('```text'), readme
print('public_overlay: ok')
