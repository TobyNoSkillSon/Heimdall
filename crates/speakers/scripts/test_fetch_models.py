#!/usr/bin/env python3
"""crates/speakers/scripts/fetch_models.py: an ordinary fetch brings the speaker models only; the AMI meeting, its
RTTMs and the 480 s clip come only with --test-data (Morgan item 11, 3 Dec). No network: downloads are faked."""
import hashlib, importlib.util, json, sys, tempfile, unittest
from pathlib import Path
from unittest import mock

spec = importlib.util.spec_from_file_location('speaker_fetch', Path(__file__).with_name('fetch_models.py'))
fm = importlib.util.module_from_spec(spec); spec.loader.exec_module(fm)

TEST_NAMES = {'ES2004a.Array1-01.wav', 'ES2004a.rttm', 'ES2004a-forced.rttm'}
REAL_MODELS = list(fm.MODELS)


def fake_rows(rows):
    """The same names with tiny payloads whose size and SHA-256 match, so fetch() checks them as it does real ones."""
    return [(name, url, len(name.encode()), hashlib.sha256(name.encode()).hexdigest()) for name, url, _, _ in rows]


class Choice(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.out = Path(temp.name)
        self.fetched = []
        def download(url, path):
            self.fetched.append(path.name)
            path.write_bytes(path.name.encode())
        patches = [mock.patch.object(fm, 'download', side_effect=download),
                   mock.patch.object(fm, 'MODELS', fake_rows(fm.MODELS)),
                   mock.patch.object(fm, 'TEST_DATA', fake_rows(fm.TEST_DATA)),
                   mock.patch.object(fm.subprocess, 'run'),
                   mock.patch.object(fm.urllib.request, 'urlopen', side_effect=AssertionError('network'))]
        for p in patches:
            p.start()
            self.addCleanup(p.stop)

    def test_the_rows_split_into_models_and_test_data(self):
        self.assertEqual({r[0] for r in fm.TEST_DATA}, TEST_NAMES)
        self.assertFalse({r[0] for r in fm.MODELS} & TEST_NAMES)
        self.assertTrue({'Nemotron-3-Diarization.q8_0.gguf', 'ReDimNet2B6.onnx'} <= {r[0] for r in fm.MODELS})

    def test_an_ordinary_fetch_brings_only_the_models_and_cuts_no_clip(self):
        fm.main([], out=self.out)
        self.assertEqual(set(self.fetched), {r[0] for r in fm.MODELS})
        self.assertFalse(any((self.out / n).exists() for n in TEST_NAMES | {fm.CLIP}))
        fm.subprocess.run.assert_not_called()
        receipts = {r['path'] for r in json.loads((self.out / 'downloads.json').read_text())}
        self.assertEqual(receipts, {r[0] for r in fm.MODELS})

    def test_test_data_brings_the_meeting_and_cuts_the_clip(self):
        with mock.patch.object(fm.shutil, 'which', return_value='/usr/bin/ffmpeg'):
            fm.main(['--test-data'], out=self.out)
        self.assertEqual(set(self.fetched), {r[0] for r in fm.MODELS} | TEST_NAMES)
        args = fm.subprocess.run.call_args[0][0]
        self.assertEqual((args[0], args[-1]), ('ffmpeg', str(self.out / fm.CLIP)))

    def test_verify_only_with_test_data_cuts_no_clip(self):
        fm.main(['--test-data', '--verify-only'], out=self.out)
        self.assertEqual(set(self.fetched), {r[0] for r in fm.MODELS} | TEST_NAMES)
        fm.subprocess.run.assert_not_called()

    def test_test_data_without_ffmpeg_says_how_to_get_it(self):
        with mock.patch.object(fm.shutil, 'which', return_value=None):
            with self.assertRaises(SystemExit) as stop:
                fm.main(['--test-data'], out=self.out)
        self.assertIn('brew install ffmpeg', str(stop.exception))

    def test_a_present_file_is_checked_not_fetched_again(self):
        fm.main([], out=self.out)
        self.fetched.clear()
        fm.main([], out=self.out)
        self.assertEqual(self.fetched, [])

    def test_downloads_lock_still_reads_the_model_rows(self):
        """scripts/downloads_lock.py finds each model's size and SHA-256 on the line holding its URL."""
        text = Path(fm.__file__).read_text()
        for name, url, size, sha in REAL_MODELS:
            line = next(l for l in text.splitlines() if url in l)
            self.assertEqual((int(line.split(',')[2]), line.split("'")[-2]), (size, sha), name)


if __name__ == '__main__':
    unittest.main()
