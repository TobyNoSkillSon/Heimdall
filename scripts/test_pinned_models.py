#!/usr/bin/env python3
"""scripts/pinned_models.py: the bundle's pinned models are named, and a cleanup that would delete one is caught
(30 Nov 2026: Decider V5 and V6 were deleted from models/ although the bundle pins them)."""
import ast, sys, tempfile, unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import pinned_models as pm


class PinnedModels(unittest.TestCase):
    def test_retired_voice_is_not_staged_or_pinned(self):
        pins = pm.pinned()
        self.assertTrue(any(p.startswith('phonon-31m-en/') for p in pins))
        self.assertFalse(any('supertonic' in p.lower() for p in pins))
        self.assertNotIn('supertonic', (pm.ROOT/'scripts/bundle_models.py').read_text().lower())

    def test_only_v13_decider_is_pinned(self):
        pins = pm.pinned()
        self.assertIn('decide/runtime-v13/libd1v13_engine.dylib', pins)
        self.assertIn('decide/runtime-v13/libmmbert_nax.dylib', pins)
        self.assertIn('decide/runtime-v13/mmbert_nax.metallib', pins)
        self.assertIn('decide/d1/mmbert-heimdall-v13/trunk.bin', pins)
        for folder in ('v5', 'v5-8bit', 'v5-4bit', 'v6', 'v6-8bit', 'v6-4bit', 'v7', 'v7-8bit', 'v7-4bit', 'v8-4bit'):
            self.assertNotIn(f'decide/d1/d1-2B-heimdall-{folder}/model.safetensors', pins)
        self.assertFalse(any('mmbert-heimdall-v9' in p or 'mmbert-heimdall-v10' in p or 'runtime-v5' in p or 'runtime-v10' in p for p in pins))

    def test_both_precisions_of_the_gaze_models_are_pinned_and_personal(self):
        """night1201 gaze-ane: round 5's 16-bit twin ships beside its 32-bit rollback; neither, nor any gaze file, in a
        public bundle (bundle_models.py drops personal_only rows there)."""
        import json
        pins = pm.pinned()
        for f in ('unigaze-toby5.mlmodelc', 'unigaze-toby5-fp16.mlmodelc'):
            self.assertIn(f'gaze/{f}/weights/weight.bin', pins)
        self.assertIn('gaze/unigaze-toby5-alone.txt', pins, 'night1201 gaze-alone: the marker ships (removing it is the rollback)')
        # day1202 gaze-r6: round 6 ships at 16 bits only, with its marker (removing either is the rollback).
        self.assertIn('gaze/unigaze-toby6-fp16.mlmodelc/weights/weight.bin', pins)
        self.assertIn('gaze/unigaze-toby6-alone.txt', pins)
        rows = json.loads((pm.ROOT / 'scripts/extra-models.lock.json').read_text())
        gaze = [r for r in rows if r['path'].startswith('gaze/')]
        self.assertTrue(gaze)
        self.assertTrue(all(r.get('personal_only') for r in gaze), [r['path'] for r in gaze if not r.get('personal_only')])

    def test_a_cleanup_of_a_pinned_folder_is_caught(self):
        pins = pm.pinned()
        self.assertTrue(pm.holds('decide/d1/mmbert-heimdall-v13', pins))
        self.assertTrue(pm.holds('decide', pins), 'a parent folder holds pinned files')
        self.assertTrue(pm.holds(str(pm.MODELS / 'decide/runtime-v13'), pins), 'absolute paths too')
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
