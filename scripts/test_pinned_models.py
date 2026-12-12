#!/usr/bin/env python3
"""scripts/pinned_models.py: the bundle's pinned models are named, and a cleanup that would delete one is caught
(30 Nov 2026: Decider V5 and V6 were deleted from models/ although the bundle pins them)."""
import ast, sys, tempfile, unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import pinned_models as pm


class PinnedModels(unittest.TestCase):
    def test_the_shipped_deciders_are_pinned(self):
        pins = pm.pinned()
        for folder in ('v8-4bit', 'v7', 'v7-8bit', 'v7-4bit', 'v6', 'v6-8bit'):
            self.assertIn(f'decide/d1/d1-2B-heimdall-{folder}/model.safetensors', pins)
        # V5 and V6 4-bit were deleted on the user's yes (5 Dec 2026) and no longer ship.
        for folder in ('v5', 'v5-8bit', 'v5-4bit', 'v6-4bit'):
            self.assertNotIn(f'decide/d1/d1-2B-heimdall-{folder}/model.safetensors', pins)

    def test_a_cleanup_of_a_pinned_folder_is_caught(self):
        pins = pm.pinned()
        self.assertTrue(pm.holds('decide/d1/d1-2B-heimdall-v7', pins))
        self.assertTrue(pm.holds('decide', pins), 'a parent folder holds pinned files')
        self.assertTrue(pm.holds(str(pm.MODELS / 'decide/d1/d1-2B-heimdall-v6-8bit'), pins), 'absolute paths too')
        folder = next(p for p in pins if p.endswith('/'))
        self.assertTrue(pm.holds(folder + 'lib/x.py', pins), 'inside a pinned folder')
        self.assertFalse(pm.holds('decide/d1-train', pins))
        self.assertFalse(pm.holds('/tmp/elsewhere', pins))
        self.assertEqual(pm.main(['--check', 'decide/d1-train']), 0)

    def test_every_lock_the_bundle_reads_is_read_here(self):
        """A new lock file in bundle_models.stage() must be added to pinned()."""
        locks = lambda src: {n.value for n in ast.walk(ast.parse(src)) if isinstance(n, ast.Constant) and isinstance(n.value, str) and n.value.endswith('.lock.json')}
        bundle = locks((pm.ROOT / 'scripts/bundle_models.py').read_text())
        here = locks((pm.ROOT / 'scripts/pinned_models.py').read_text())
        self.assertEqual(bundle - here - {'crates/app/src/model_downloads.lock.json'}, set())

    def test_mark_names_the_files_in_each_folder(self):
        with tempfile.TemporaryDirectory() as d:
            models = Path(d)
            (models / 'decide/d1/d1-2B-heimdall-v5').mkdir(parents=True)
            n = pm.mark(['decide/d1/d1-2B-heimdall-v5/model.safetensors', 'gone/x.bin'], models)
            self.assertEqual(n, 1)
            text = (models / 'decide/d1/d1-2B-heimdall-v5' / pm.MARKER).read_text()
            self.assertIn('do not delete', text)
            self.assertIn('decide/d1/d1-2B-heimdall-v5/model.safetensors', text)


if __name__ == '__main__':
    unittest.main()
