import base64
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
import wave

import voice_pack as pack

TEMPLATE = Path(__file__).resolve().parents[1] / "docs/engines/voice-template"


class Packs(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.source = self.root / "source"
        shutil.copytree(TEMPLATE, self.source)
        self.key = "example.wave"

    def update(self, name, **values):
        file = self.source / name
        file.write_text(json.dumps({**json.loads(file.read_text()), **values}))

    def test_select_and_configure(self):
        path = pack.manage(self.root, "install", self.source)
        frames = [("hello", dict(capability="speech", defaults={"speaker": "High"})),
                  ("request", dict(text="Sample", voice={})),
                  ("request", dict(text="Sample", voice={"preset": "Low"})),
                  ("cancel", {})]
        lines = "".join(json.dumps(dict(v=1, id=str(i), type=k, data=d)) + "\n"
                        for i, (k, d) in enumerate(frames))
        result = subprocess.run([path / "runtime"], cwd=path, input=lines, text=True,
                                capture_output=True, check=True, timeout=5)
        replies = [json.loads(row) for row in result.stdout.splitlines()]
        self.assertEqual([r["type"] for r in replies], ["ready", "result", "result", "error"])
        self.assertEqual([r["id"] for r in replies], list("0123"))
        high, low = [base64.b64decode(r["data"]["pcm_b64"]) for r in replies[1:3]]
        self.assertEqual(len(high), 9600)
        self.assertNotEqual(high, low)
        self.assertFalse((self.root / "engines-trust.json").exists())

    def test_roundtrip(self):
        original = self.source / "native.wav"
        with wave.open(str(original), "wb") as w:
            w.setparams((2, 3, 96000, 0, "NONE", ""))
            w.writeframes(bytes.fromhex("010000ffffff000080ffff7f") * 31)
        before = original.read_bytes()
        manifest, meta = pack.inspect_pack(TEMPLATE)
        self.update("manifest.json", assets=manifest["assets"] + ["native.wav"])
        self.update("voice.json", files={**meta["files"], "native.wav": pack.digest(original)})
        path = pack.manage(self.root, "install", self.source)
        self.update("voice.json", version="2")
        pack.manage(self.root, "install", self.source)
        self.assertEqual(pack.inspect_pack(path)[1]["version"], "2")
        pack.manage(self.root, "rollback", self.key)
        self.assertEqual(pack.inspect_pack(path)[1]["version"], "1.0.0")
        removed = pack.manage(self.root, "remove", self.key)
        self.assertFalse(path.exists())
        self.assertEqual((removed / "native.wav").read_bytes(), before)
        pack.manage(self.root, "rollback", self.key)
        self.assertEqual((path / "native.wav").read_bytes(), before)
        self.assertEqual(original.read_bytes(), before)

    def test_repair_damaged_live(self):
        path = pack.manage(self.root, "install", self.source)
        self.update("voice.json", version="2")
        pack.manage(self.root, "install", self.source)
        (path / "wave.json").write_text("corrupt")
        pack.manage(self.root, "rollback", self.key)
        self.assertEqual(pack.inspect_pack(path), pack.inspect_pack(TEMPLATE))

    def test_selected_package_stays_in_place(self):
        path = pack.manage(self.root, "install", self.source)
        (self.root / "engines-state.json").write_text(json.dumps({"selected": {"speech": "pkg:" + self.key}}))
        with self.assertRaises(ValueError):
            pack.manage(self.root, "remove", self.key)
        self.assertTrue(path.is_dir())

    def test_bad_revision_preserves_live(self):
        path = pack.manage(self.root, "install", self.source)
        (self.source / "wave.json").write_text("{}")
        with self.assertRaises(ValueError):
            pack.manage(self.root, "install", self.source)
        self.assertEqual(pack.inspect_pack(path), pack.inspect_pack(TEMPLATE))

    def test_outside_target(self):
        catalog = self.root / "engines"
        catalog.mkdir()
        (catalog / self.key).symlink_to(self.source)
        with self.assertRaises(ValueError):
            pack.manage(self.root, "install", self.source)
        with self.assertRaises(ValueError):
            pack.manage(self.root, "remove", "../source")
        self.assertEqual(pack.inspect_pack(self.source), pack.inspect_pack(TEMPLATE))

    def test_refuse_foreign_files(self):
        (self.source / "extra").symlink_to(TEMPLATE / "runtime")
        with self.assertRaises(ValueError):
            pack.inspect_pack(self.source)

    def test_refuse_another_model(self):
        pack.manage(self.root, "install", self.source)
        self.update("voice.json", model="unrelated")
        with self.assertRaises(ValueError):
            pack.manage(self.root, "install", self.source)


if __name__ == "__main__":
    unittest.main()
