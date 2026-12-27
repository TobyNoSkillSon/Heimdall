"""CPU-only audit of all three weightless templates and optional exported sources."""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import re
import unittest
import zlib

ROOT = Path(__file__).resolve().parents[1]
LOCK = ROOT / 'crates/archive/embedding'
NATIVE = LOCK / 'native'
PACKED = (NATIVE / 'ane-graphs.deflate').read_bytes()
PLAN = json.loads(zlib.decompress(PACKED, -15))


class Assets(unittest.TestCase):
    def test_graph_integrity(self):
        src = (NATIVE / 'Sources/EmbeddingWorker/ANEConversion.swift').read_text()
        self.assertIn(hashlib.sha256(PACKED).hexdigest(), src)
        self.assertIn("shutil.copy2(PACKAGE / 'ane-graphs.deflate'", (ROOT / 'scripts/build_embedding_native.py').read_text())
        self.assertNotIn('embeddinggemma2/ane/', (ROOT / 'scripts/bundle_models.py').read_text())
        lock = json.loads((LOCK / 'ane.lock.json').read_text())
        self.assertEqual({row['path']: row['sha256'] for row in lock['files']},
                         {'embeddinggemma2/ane/' + t['folder'] + '/' + name: digest
                          for t in PLAN for name, digest in t['digests'].items()})

    def test_metadata_and_paths(self):
        for t in PLAN:
            self.assertEqual(set(t['files']), {'model.mil', 'metadata.json', 'coremldata.bin', 'analytics/coremldata.bin'})
            for path, encoded in t['files'].items():
                data = base64.b64decode(encoded, validate=True)
                self.assertNotRegex(data, rb'/Users/|/Volumes/|/private/var/|/opt/homebrew/|@gmail[.]com')
                if path != 'model.mil':
                    self.assertEqual(hashlib.sha256(data).hexdigest(), t['digests'][path])

    def test_no_learned_literals(self):
        self.assertEqual(len(PLAN), 3)
        allowed = set("0x1p+4 -0x1.388p+13 0x1p+0 inf 0x1.1p-20 0x1.6ap+4 0x1p-1 0x1.bb8p+4 0x1p+1 0x1p+3 0x1.9p+5 0x1.a38p-14 0x0p+0 0x1.47cp-6 0x1.e5p+0 0x1.197998p-40".split())
        for t, count in zip(PLAN, [168, 0, 369]):
            mil = base64.b64decode(t['files']['model.mil']).decode()
            self.assertEqual(len(re.findall(r'[{][{](?:language_model|audio_tower)', mil)), count)
            self.assertLessEqual(set(re.findall(r'val = fp(?:16|32)\((?![{])(.*?)\)', mil)), allowed)
            for line in mil.splitlines():
                if 'val = tensor<fp' in line and 'BLOBFILE' not in line:
                    self.assertRegex(line, r'[{][{]language_model.layers.[0-9]+.layer_scalar[}][}]')

    def test_blob_coverage(self):
        for t, count in zip(PLAN, [423, 215, 273]):
            mil = base64.b64decode(t['files']['model.mil']).decode()
            offsets = set(map(int, re.findall(r'offset = uint64\(([0-9]+)\)', mil)))
            self.assertEqual(len(offsets), count)
            self.assertEqual(offsets, {r['offset'] for r in t['rows']})
            self.assertEqual(len(t['rows']), count)

    def test_engine_parity(self):
        if not export:
            self.skipTest('supply --export for cross-tree comparison')
        archive = Path('crates/archive')
        paths = [archive / 'embedding/ane.lock.json', archive / 'src/embedding.rs',
                 archive / 'src/embedding_power.rs', archive / 'src/lib.rs',
                 archive / 'embedding/native/ane-graphs.deflate']
        paths += [archive / 'src/embed_v2' / name for name in ('source.rs', 'queue.rs', 'mod.rs', 'backfill.rs')]
        paths += [p.relative_to(ROOT) for p in (ROOT / archive / 'embedding/native/Sources').rglob('*.swift')]
        for rel in paths:
            self.assertEqual((ROOT / rel).read_bytes(), (export / rel).read_bytes(), str(rel))
        for tree in (ROOT, export):
            lock = json.loads((tree / archive / 'embedding/assets.lock.json').read_text())
            self.assertEqual(lock['revision'], json.loads((LOCK / 'ane.lock.json').read_text())['revision'])


export = None
if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--export', type=Path)
    export = parser.parse_args().export
    unittest.main(argv=[__file__])
