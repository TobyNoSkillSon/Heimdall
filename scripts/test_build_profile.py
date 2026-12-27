"""Toby, 4 Dec 19:53: "short ones for just fixing bugs and checking whether it works, and for the public release we only
have the long one." His own editions build in [profile.fast]; the public edition and check.sh --release in
[profile.release]; the short full check runs the public edition's gates only when public code changed."""
import os, re, subprocess, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def block(path, start, end):
    """The lines of a script from the one starting with `start` through the one starting with `end`."""
    lines = (ROOT / path).read_text().splitlines()
    i = next(n for n, l in enumerate(lines) if l.startswith(start))
    j = next(n for n, l in enumerate(lines[i:], i) if l.startswith(end))
    return "\n".join(lines[i:j + 1])


class Profiles(unittest.TestCase):
    def test_release_stays_the_long_one_and_fast_drops_lto(self):
        p = tomllib.loads((ROOT / "Cargo.toml").read_text())["profile"]
        self.assertEqual((p["release"]["lto"], p["release"]["codegen-units"]), ("thin", 1))
        self.assertEqual(p["fast"]["inherits"], "release")
        self.assertIs(p["fast"]["lto"], False)
        self.assertGreater(p["fast"]["codegen-units"], 1)

    def profile(self, editions, override=""):
        snippet = block("scripts/bundle.sh", 'if [[ -n "${HEIMDALL_BUILD_PROFILE:-}" ]]', 'echo "build profile:')
        env = {**os.environ, "HEIMDALL_BUILD_PROFILE": override, "CARGO_TARGET_DIR": "/t"}
        r = subprocess.run(["bash", "-c", f"EDITIONS=({editions})\n{snippet}\necho \"$PROFILE $OUT\""],
                           capture_output=True, text=True, env=env)
        return r.stdout.strip()

    def test_bundle_picks_the_profile_by_edition(self):
        self.assertEqual(self.profile("t3"), "fast /t/fast")
        self.assertEqual(self.profile("personal"), "fast /t/fast")
        self.assertEqual(self.profile("public"), "release /t/release")
        self.assertEqual(self.profile("personal public"), "release /t/release")
        self.assertEqual(self.profile("t3", "release"), "release /t/release")

    def test_bundle_builds_and_copies_from_the_chosen_profile_only(self):
        text = (ROOT / "scripts/bundle.sh").read_text()
        self.assertNotIn("cargo build --release", text)
        self.assertNotIn("$CARGO_TARGET_DIR/release", text)


class PublicGates(unittest.TestCase):
    def setUp(self):
        self.repo = Path(tempfile.mkdtemp())
        git = lambda *a: subprocess.run(["git", "-C", str(self.repo), *a], check=True, capture_output=True)
        self.git = git
        git("init", "-q"); git("config", "user.email", "t@t"); git("config", "user.name", "t")
        (self.repo / "crates/app/src").mkdir(parents=True)
        (self.repo / "crates/app/src/lib.rs").write_text("fn a() {}\n")
        git("add", "-A"); git("commit", "-qm", "a"); git("tag", "installed-t3-2026-12-04-1658")

    def changed(self):
        fn = block("scripts/check.sh", "public_changed() {", "}")
        return subprocess.run(["bash", "-c", f"{fn}\npublic_changed"], cwd=self.repo).returncode == 0

    def commit(self, path, text):
        (self.repo / path).parent.mkdir(parents=True, exist_ok=True)
        (self.repo / path).write_text(text)
        self.git("add", "-A"); self.git("commit", "-qm", path)

    def test_private_only_change_skips_the_public_gates(self):
        self.commit("crates/islands/src/lib.rs", "fn island() {}\n")
        self.assertFalse(self.changed())

    def test_a_public_cfg_runs_them(self):
        self.commit("crates/app/src/x.rs", '#[cfg(feature = "public")]\nfn p() {}\n')
        self.assertTrue(self.changed())

    def test_no_install_tag_runs_them(self):
        self.git("tag", "-d", "installed-t3-2026-12-04-1658")
        self.assertTrue(self.changed())


if __name__ == "__main__":
    unittest.main()
