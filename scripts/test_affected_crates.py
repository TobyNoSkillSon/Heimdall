"""scripts/affected_crates.py: the day loop's selection never leaves out a crate a change can reach."""
import sys, unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import affected_crates as a  # noqa: E402

BY_DIR, DEPS = a.packages()
READS, LAB = a.path_reads(BY_DIR)


def pick(*files):
    return a.affected(list(files), BY_DIR, DEPS, READS, LAB)


class Selection(unittest.TestCase):
    def test_a_crate_brings_every_crate_that_depends_on_it(self):
        picked = pick("crates/archive/src/lib.rs")
        for name in ["heimdall-archive", "capture", "screen", "heimdall-night", "voicebank", "app"]:
            self.assertIn(name, picked)
        self.assertNotIn("splash", picked)

    def test_dependents_are_transitive(self):
        # home -> archive -> capture -> screen -> app
        self.assertTrue({"heimdall-home", "heimdall-archive", "capture", "screen", "app", "splash"} <= pick("crates/home/src/lib.rs"))

    def test_a_crate_whose_files_another_reads_brings_the_reader(self):
        # app's tests read ../agent/tests/fixtures/mock-adapter.py; app also depends on agent.
        self.assertIn("app", pick("crates/agent/tests/fixtures/mock-adapter.py"))
        # archive's sources name ../speakers/ paths without depending on speakers.
        self.assertIn("heimdall-archive", pick("crates/speakers/src/lib.rs"))

    def test_a_leaf_change_stays_small(self):
        picked = pick("crates/app/src/main.rs")
        self.assertIn("app", picked)
        # agent's tests read ../app/ fixtures, so agent and its users (t3, ui) follow; nothing below them.
        self.assertTrue(picked.isdisjoint({"listen", "speak", "speakers", "decide", "splash", "heimdall-archive", "capture"}))

    def test_files_outside_crates_select_everything(self):
        for f in ["Cargo.lock", "Cargo.toml", ".config/nextest.toml", "docs/install.md", "skills/heimdall/models/SKILL.md",
                  "scripts/bundle.sh", "ARCHITECTURE.md", "models/manifest.json", "crates/drama-engine/src/main.rs"]:
            self.assertIsNone(pick(f), f)

    def test_lab_reaches_only_the_crates_naming_its_fixtures(self):
        self.assertEqual(pick("lab/some-experiment/run.log"), set())
        self.assertIn("speak", pick("lab/word-check-1027/takes.jsonl"))  # crates/speak/tests/word_check_takes.rs
        self.assertIn("app", pick("lab/goals/mock-runner.py"))
        self.assertIn("ui", pick("lab/ui-renders/personalise/test-mark.svg"))

    def test_a_tasks_brief_selects_nothing(self):
        self.assertEqual(pick("BRIEF.md", "COORD.md"), set())

    def test_agent_worktrees_and_research_notes_select_nothing(self):
        # Untracked in the main checkout (13 Nov): they made every --change run there select ALL.
        self.assertEqual(pick(".claude/worktrees/cn-app/crates/app/src/main.rs", ".claude/settings.local.json",
                              "research/notes.md"), set())

    def test_the_standalone_ming_crates_select_nothing(self):
        # Their own workspace since 14 Nov; nothing in Heimdall's reads them.
        self.assertEqual(pick("crates/ming-tts/src/lib.rs", "crates/ming-arsenal-runner/Cargo.toml"), set())

    def test_a_moved_file_counts_its_old_place_too(self):
        # git reports a rename under its new name only; a fixture moved out of a crate must still select that crate.
        import subprocess, tempfile
        repo = Path(tempfile.mkdtemp())
        run = lambda *c: subprocess.run(["git", "-C", str(repo), *c], check=True, capture_output=True)
        run("init", "-q", "-b", "main"); run("config", "user.email", "t@t"); run("config", "user.name", "t")
        (repo / "crates/a").mkdir(parents=True); (repo / "crates/a/fixture.txt").write_text("x" * 200)
        run("add", "-A"); run("commit", "-qm", "base")
        (repo / "crates/b").mkdir(parents=True); run("mv", "crates/a/fixture.txt", "crates/b/fixture.txt")
        root, a.ROOT = a.ROOT, repo
        try:
            self.assertIn("crates/a/fixture.txt", a.changed_files("main"))
        finally:
            a.ROOT = root


class T3nativeStep(unittest.TestCase):
    """---- t3native ---- round 3 (F34): `check.sh --change` runs the Heimdall T3 edition step whenever the change reaches
    a crate it builds, and its crate lists never drift from the crates that have a `t3native` feature."""

    @staticmethod
    def lists():
        import re
        text = (a.ROOT / "scripts/check.sh").read_text()
        array = re.search(r"^T3NATIVE=\((.*)\)$", text, re.M).group(1)
        crates = re.search(r"^T3NATIVE_CRATES='(.*)'$", text, re.M).group(1)
        return set(re.findall(r"-p (\S+)", array)), set(crates.split("|"))

    def test_the_lists_are_the_crates_with_a_t3native_feature(self):
        featured = {p["name"] for p in BY_DIR.values() if "t3native" in p.get("features", {})}
        array, crates = self.lists()
        self.assertEqual(array, featured)
        self.assertEqual(crates, featured)

    def test_a_change_below_the_app_reaches_the_t3_step(self):
        _, crates = self.lists()
        for f in ["crates/capture/src/lib.rs", "crates/listen/src/lib.rs", "crates/speak/src/lib.rs", "crates/archive/src/forget.rs",
                  "crates/screen/src/lib.rs", "crates/journal/src/screen.rs"]:
            self.assertTrue(pick(f) & crates, f)


if __name__ == "__main__":
    unittest.main()
