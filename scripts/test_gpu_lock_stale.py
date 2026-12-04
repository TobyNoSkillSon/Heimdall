"""scripts/gpu_lock_stale.sh: a GPU lock whose holder pid is dead is removed at once; a live holder's lock never is."""
import json, os, subprocess, tempfile, time, unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "gpu_lock_stale.sh"


def dead_pid():
    p = subprocess.Popen(["true"]); p.wait()
    return p.pid


def stale(lock):
    return subprocess.run([str(SCRIPT), str(lock)], capture_output=True, text=True).returncode == 0


class GpuLock(unittest.TestCase):
    def setUp(self):
        self.lock = Path(tempfile.mkdtemp()) / "gpu-lock"  # private, so the Mac's real lock is never touched

    def test_check_sh_file_left_by_a_dead_pid_is_removed(self):
        self.lock.write_text(f"check.sh pid {dead_pid()} (/x, 12:00:00, /x/run)\n")
        self.assertTrue(stale(self.lock)); self.assertFalse(self.lock.exists())

    def test_check_sh_file_of_a_live_pid_is_kept(self):
        self.lock.write_text(f"check.sh pid {os.getpid()} (/x, 12:00:00, /x/run)\n")
        self.assertFalse(stale(self.lock)); self.assertTrue(self.lock.exists())

    def test_bench_directory_left_by_a_dead_pid_is_removed(self):
        # The 4 Dec case: the V8 scorer (decider-v8-score) died and its directory lock held the model tests an hour.
        self.lock.mkdir(); (self.lock / "owner.json").write_text(json.dumps({"owner": "decider-v8-score", "pid": dead_pid(), "since": 0}))
        self.assertTrue(stale(self.lock)); self.assertFalse(self.lock.exists())

    def test_bench_directory_of_a_live_pid_is_kept_however_old(self):
        self.lock.mkdir(); (self.lock / "owner.json").write_text(json.dumps({"owner": "train", "pid": os.getpid(), "since": 0}))
        os.utime(self.lock, (time.time() - 86400,) * 2)
        self.assertFalse(stale(self.lock)); self.assertTrue(self.lock.exists())

    def test_a_directory_still_writing_its_owner_is_kept(self):
        self.lock.mkdir()
        self.assertFalse(stale(self.lock)); self.assertTrue(self.lock.exists())

    def test_a_directory_without_owner_for_over_a_minute_is_removed(self):
        self.lock.mkdir(); os.utime(self.lock, (time.time() - 120,) * 2)
        self.assertTrue(stale(self.lock)); self.assertFalse(self.lock.exists())

    def test_no_lock_is_not_stale(self):
        self.assertFalse(stale(self.lock))


if __name__ == "__main__":
    unittest.main()
