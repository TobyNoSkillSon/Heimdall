"""Small offline fixtures. No network, runtime, or real model directories."""
from pathlib import Path
import hashlib
import json
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bundle_models as bundle
import check_model_credits as audit


class PublicModels(unittest.TestCase):
    def test_exact_catalogue_and_credits(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            resources = root/'Resources'
            folder = root/'models/phonon-31m-en'
            folder.mkdir(parents=True)
            data = json.dumps([dict(name='Someone', id='abc'), dict(name='Edwin', id=bundle.EDWIN)]).encode()
            (folder/'voices.json').write_bytes(data)
            assets = json.loads((audit.ROOT/'crates/speak/scripts/phonon.lock.json').read_text())['assets']
            next(r for r in assets if r['file'] == 'voices.json')['sha256'] = hashlib.sha256(data).hexdigest()
            with patch.object(bundle, 'ROOT', root):
                rows, catalogue = bundle.public_phonon(assets, resources/'models')
                (folder/'voices.json').write_text('[]')
                with self.assertRaisesRegex(RuntimeError, 'Changed Phonon'):
                    bundle.public_phonon(assets, resources/'models')
            self.assertEqual(len(rows), 4)
            self.assertEqual(catalogue['source_sha256'], bundle.digest(resources/'models'/catalogue['path']))
            for name, _ in rows:
                path = resources/'models'/name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b'fixture')
            shutil.copytree(audit.ROOT/'licenses', resources/'licenses')
            for name in ['NOTICE', 'THIRD_PARTY_NOTICES.md', 'crates/app/src/model_downloads.lock.json']:
                shutil.copy(audit.ROOT/name, resources)
            shutil.copy(audit.ROOT/'crates/speakers/vendor/nemo-speech/NOTICE', resources/'licenses/nemo-NOTICE.txt')
            shutil.copy(audit.ROOT/'crates/capture/vendor/flexaudio/NOTICE.md', resources/'licenses/flexaudio-NOTICE.md')
            errors = audit.check(resources)
            self.assertEqual(errors, [], errors)
            (resources/'licenses/OpenMDW-1.1.txt').write_text('truncated')
            (resources/'models/phonon-31m-en/voices/other.safetensors').write_text('extra')
            (resources/'model_downloads.lock.json').write_text('{}')
            errors = audit.check(resources)
            for reason in ['OpenMDW', 'Public Phonon', 'model_downloads.lock.json']:
                self.assertTrue(any(reason in e for e in errors), errors)

    def test_ultra_and_no_gaze_or_optional_voices(self):
        groups = json.loads((audit.ROOT/'crates/app/src/model_downloads.lock.json').read_text())['groups']
        files = [f for g in groups for f in g['files']]
        self.assertEqual(len(files), len({f['path'] for f in files}))
        for f in files:
            self.assertRegex(f['url'], r'^https://huggingface.co/[^/]+/[^/]+/resolve/[0-9a-f]{40}/')
            self.assertRegex(f['sha256'], r'^[0-9a-f]{64}$')
            self.assertGreater(f['bytes'], 0)
            self.assertNotRegex(str(f).lower(), 'gaze|phonon|jarvis|drama3')
        ultra = next(g['files'] for g in groups if g['id'] == 'parakeet')
        self.assertEqual(len(ultra), 20)
        self.assertTrue(all('FluidInference/parakeet-ultra-coreml/resolve/95eaa59a' in f['url'] for f in ultra))
        self.assertEqual(sum(f['bytes'] for f in ultra), 632165613)


if __name__ == '__main__':
    unittest.main()
