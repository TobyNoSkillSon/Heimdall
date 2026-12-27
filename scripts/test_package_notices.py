"""Offline completeness checks for the public notice inventory (Python 3.11+)."""
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('notices', Path(__file__).with_name('package_notices.py'))
notices = importlib.util.module_from_spec(spec)
spec.loader.exec_module(notices)


class PackageNotices(unittest.TestCase):
    def test_inventory(self):
        import tomllib
        expected = set()
        for lock in notices.CARGO:
            for p in tomllib.loads((notices.ROOT / lock).read_text())['package']:
                if 'source' in p or p['name'] == 'pokka-core':
                    expected.add((f"Rust {p['name']}-{p['version']}", lock))
        for path, p in json.loads((notices.ROOT / notices.NPM).read_bytes())['packages'].items():
            if path:
                expected.add((f"npm {path.split('node_modules/')[-1]}-{p['version']}", path))
        index, body = (notices.ROOT / notices.OUTPUT).read_text().split('\nFull texts\n')
        texts = dict(re.findall(r'^\[([a-f0-9]{16})\]\n(.*?)(?=^\[[a-f0-9]{16}\]\n|\Z)', body, re.M | re.S))
        for ref, text in texts.items():
            self.assertEqual(hashlib.sha256(text.strip().encode()).hexdigest()[:16], ref)
        actual = []
        for entry in re.split(r'\n(?=Rust |npm )', index)[1:]:
            title, docs = entry.split('\n', 1)
            package, licence, origins = title.split(' | ')
            actual.extend((package, origin) for origin in origins.split(', '))
            terms = '\n'.join(texts[ref] for ref in re.findall(r'^  \[(\w+)\]', docs, re.M))
            self.assertGreater(len(terms), 500, package)
            if licence == 'MIT':
                self.assertIn('permission is hereby granted', terms.lower(), package)
            if package.startswith('Rust wgpu-hal-'):
                self.assertIn('Apache License', terms)
            if package.startswith('Rust cfg_aliases-'):
                self.assertIn('NOTICES.md', docs)
        self.assertCountEqual(expected, actual)

    def test_offline_checks(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for path in (*notices.INPUTS, notices.OUTPUT):
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_bytes((notices.ROOT / path).read_bytes())
            with patch.object(notices, 'ROOT', root):
                notices.check(root)
                with self.assertRaises(SystemExit):
                    notices.check(self.damaged_copy(root))
                (root / notices.NPM).write_bytes(b'{}')
                with self.assertRaises(SystemExit):
                    notices.check()

    @staticmethod
    def damaged_copy(root):
        resources = root / 'Resources'
        (resources / 'licenses').mkdir(parents=True)
        (resources / notices.OUTPUT).write_bytes(b'truncated')
        return resources


if __name__ == '__main__':
    unittest.main()
