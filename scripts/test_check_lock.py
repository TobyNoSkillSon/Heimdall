"""scripts/check.sh: a second run in the same worktree stops at once and names the running one; --status reports it."""
import os, subprocess, tempfile, time, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRATCH = tempfile.mkdtemp()
LOCK = Path(SCRATCH) / "heimdall-check.lock"  # a private lock, so a real check running here is never touched
ENV = {**{k: v for k, v in os.environ.items() if k != "HEIMDALL_CHECK_LOCKED"}, "HEIMDALL_CHECK_LOCK": str(LOCK)}


class GameGuard(unittest.TestCase):
    def test_game_blocks_ui_suites_before_launch(self):
        source = (ROOT / "scripts/check.sh").read_text()
        guard = source.split("check_game_session() {", 1)[1].split("\n}", 1)[0]
        self.assertIn("check_game_session || exit 1", source)
        self.assertIn("check_game_session ||", source.split("nextest() {",1)[1].split("\n}",1)[0])
        candidate = source.split("run_candidate() {", 1)[1].split("\n}", 1)[0]
        self.assertIn("check_game_session", candidate.split("step candidate-build")[1].split("step candidate-verify")[0])
        for name, allowed in [("/Volumes/Games/SteamApps/common/Strategy/Strategy.app/Contents/MacOS/Strategy", False),
                              (r"C:\Steam\steamapps\common\Rogue Tower\Rogue Tower.exe", False),
                              ("/Applications/Steam.app/Contents/MacOS/steam_osx", True),
                              ("/Steam/steamapps/downloading/helper", True),
                              (r"C:\Program Files (x86)\Steam\steamapps\common\Democracy 4\Democracy4.exe", False),
                              ("wine", False), ("/opt/bin/wine64", False), ("wineserver", True), ("wine.log", True),
                              ("Sikarugir", False), ("Democracy 4", False), ("wine64-preloader", False),
                              (r"C:\Games\Democracy 4.exe", False), ("steam.exe\n/opt/WINE-preloader\nother", False),
                              ("steam.exe", True), ("steamwebhelper.exe", True), ("/steamapps/common/x/game.exe.log", True),
                              ("Democracy4.exe", False), ("/tmp/democracy4.exe.log", True), ("cargo\n/bin/bash", True)]:
            # Exercise the actual shell guard, with no process query or app startup.
            fake = guard.replace("/bin/ps -axo comm=", 'printf "%s" "$FIXTURE"')
            result = subprocess.run(["bash","-c","check_game_session() {"+fake+"\n}\ncheck_game_session"],
                                    env={**os.environ,"FIXTURE":name},capture_output=True)
            self.assertEqual(result.returncode == 0, allowed, name)

class Lock(unittest.TestCase):
    def setUp(self):
        # Stand in for a running check: hold the lock as scripts/check.sh does, with its info line.
        self.holder = subprocess.Popen(["lockf", "-k", "-s", "-t", "0", str(LOCK), "sleep", "30"])
        # Wait until the stand-in really holds the lock, or the check under test would take it and run for real.
        for _ in range(300):
            if subprocess.run(["lockf", "-k", "-s", "-t", "0", str(LOCK), "true"]).returncode == 75:
                break
            time.sleep(0.05)
        else:
            self.fail("the stand-in never took the lock")
        LOCK.with_name(LOCK.name + ".info").write_text("pid 1, tests since 00:00:00, log /x/target/check/run\n")

    def tearDown(self):
        self.holder.kill()
        self.holder.wait()
        LOCK.with_name(LOCK.name + ".info").unlink(missing_ok=True)

    def test_a_second_run_stops_at_once_and_names_the_first(self):
        began = time.time()
        r = subprocess.run([str(ROOT / "scripts/check.sh"), "--change"], capture_output=True, text=True, env=ENV)
        self.assertEqual(r.returncode, 75, r.stderr)
        self.assertIn("/x/target/check/run", r.stderr)
        self.assertLess(time.time() - began, 5, "it must not wait for the running check")

    def test_status_reports_the_running_check(self):
        r = subprocess.run([str(ROOT / "scripts/check.sh"), "--status"], capture_output=True, text=True, env=ENV)
        self.assertEqual(r.returncode, 0)
        self.assertIn("running: pid 1", r.stdout)


if __name__ == "__main__":
    unittest.main()
