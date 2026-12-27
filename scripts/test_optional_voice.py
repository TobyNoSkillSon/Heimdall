import tempfile
import unittest
from unittest.mock import patch
from optional_voice import CATALOG, Path, digest, assemble, inspect_pack, audit

class OptionalPacks(unittest.TestCase):
    def test_inventory(self):
        for name, count in zip(("kokoro-82m","pocket-tts","ming-tts-native"),(28,6,1)):
            spec=CATALOG[name]
            self.assertEqual(len(set(spec["speakers"])),count)
            self.assertIn(spec["default"],spec["speakers"])
            self.assertIsNone(spec["approved_runtime_sha256"])
            self.assertIsNone(spec["approved_notice_sha256"])
            for g in spec["groups"].values():
                self.assertRegex(g["revision"],r"^[a-f0-9]{40}$")
                for path,(size,sha) in g["files"].items():
                    self.assertGreater(size,0)
                    self.assertRegex(sha,r"^[a-f0-9]{64}$")
                    self.assertNotIn("..",Path(path).parts)
                    self.assertFalse(Path(path).is_absolute())
        self.assertIsNone(CATALOG["kokoro-82m"]["reference"])
        self.assertNotIn("cosette",CATALOG["pocket-tts"]["speakers"])

    def test_offline_assembly_needs_every_pin_and_checks_copy(self):
        with tempfile.TemporaryDirectory() as d:
            base=Path(d)
            runtime,notice,data=[base/x for x in ("engine","credit","model.bin")]
            for f in (runtime,notice,data):f.write_bytes(f.name.encode())
            spec=dict(model="Test",default="One",speakers=["One"],reference=None,
                groups={"test":{"revision":"0"*40,"files":{"model.bin":[9,digest(data)]}}},
                approved_runtime_sha256=None,approved_notice_sha256=digest(notice))
            with patch.dict(CATALOG,{"test":spec}):
                target=base/"heimdall.test"
                args=("test",{"test":base},runtime,notice,target)
                with self.assertRaises(ValueError):assemble(*args)
                spec["approved_runtime_sha256"]=digest(runtime)
                assemble(*args)
                self.assertEqual(inspect_pack(target)[1]["speakers"],["One"])
                with self.assertRaises(ValueError):assemble(*args)
                data.write_bytes(b"bad")
                self.assertEqual(audit("test",{"test":base})[2],["weights/model.bin"])
                with self.assertRaises(ValueError):assemble(*args[:-1],base/"invalid")
                self.assertFalse((base/"invalid").exists())
if __name__=="__main__":unittest.main()
