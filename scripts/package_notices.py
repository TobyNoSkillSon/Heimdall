#!/usr/bin/env python3
"""Check offline by default. Regenerate with Python 3.11+ and --write.
Reads locked archives from Cargo/npm caches or HTTPS, never runs package code.
"""
import argparse
import base64
import hashlib
import html
import io
import json
import os
from pathlib import Path
import re
import tarfile
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
CARGO = ('Cargo.lock', 'crates/decide/engine-v5/Cargo.lock', 'crates/decide/engine-v5/nax/Cargo.lock')
NPM = 'crates/agent/runtime/package-lock.json'
EXTRA = 'licenses/package_notice_sources.json'
OUTPUT = 'licenses/Package-NOTICES.txt'
INPUTS = (*CARGO, NPM, EXTRA, 'scripts/package_notices.py', 'licenses/Apache-2.0.txt', 'licenses/ptts-MIT.txt',
          'licenses/Pi-MIT.txt', 'licenses/Pokka-ATTRIBUTION.md')
LEGAL = re.compile(r'^(?:licen[cs]es?|copying|unlicen[cs]e|notices?|copyright|third.party.notice[s]?|patents)(?:[-_. ].*)?$', re.I)
PTTS = '49b9033e44ab0fbb935973eca3213757644d1bbb'


def fingerprint():
    return ''.join(f'{hashlib.sha256((ROOT / path).read_bytes()).hexdigest()}  {path}\n'
                   for path in INPUTS)


def archive(path, url, algorithm, digest, offline):
    if path.is_file():
        data = path.read_bytes()
    elif offline:
        raise SystemExit(f'Missing cached archive: {url}')
    else:
        with urllib.request.urlopen(url, timeout=60) as response:
            data = response.read()
    if hashlib.new(algorithm, data).digest() != digest:
        raise SystemExit(f'Archive checksum mismatch: {url}')
    return tarfile.open(fileobj=io.BytesIO(data), mode='r:gz')


def documents(tar):
    result = {}
    for entry in tar:
        if not entry.isfile():
            continue
        name = entry.name.split('/', 1)[-1]
        if LEGAL.fullmatch(Path(name).name) and not name.endswith(('.rs', '.js', '.ts', '.map')):
            text = tar.extractfile(entry).read().decode('utf-8-sig').strip()
            if text and not text.startswith('../LICENSE'):
                result[name] = text
    return result


def generate(args):
    import tomllib
    extras = json.loads((ROOT / EXTRA).read_bytes())
    apache = (ROOT / 'licenses/Apache-2.0.txt').read_text().split('\n\n', 1)[1]
    texts = {}
    rows = []

    def add(kind, package, licence, origins, docs):
        key = f'{kind} {package}'
        if key in extras:
            for source, text in extras.pop(key).items():
                docs[source] = text
        # Some workspace subcrates omit the shared licence. Select Apache
        # where offered as an alternative, retaining all included notices.
        if 'Apache-2.0' in licence and not any('Apache License' in t for t in docs.values()):
            docs['Apache-2.0.txt'] = apache
        if not any(len(t) >= 500 and ('/' not in path or path.startswith('https://'))
                   for path, t in docs.items()):
            raise SystemExit(f'Review missing licence for {key}')
        rows.append(f'{key} | {licence} | {", ".join(origins)}')
        for path, text in sorted(docs.items()):
            text = '\n'.join(line.rstrip() for line in text.strip().splitlines())
            ref = hashlib.sha256(text.encode()).hexdigest()[:16]
            if texts.setdefault(ref, text) != text:
                raise SystemExit('Text identifier collision')
            rows.append(f'  [{ref}] {path}')

    crates = {}
    for lock in CARGO:
        for p in tomllib.loads((ROOT / lock).read_text())['package']:
            if 'source' in p or p['name'] == 'pokka-core':
                key = (p['name'], p['version'], p.get('source'), p.get('checksum'))
                crates.setdefault(key, []).append(lock)
    for (name, version, source, checksum), locks in sorted(crates.items()):
        package = f'{name}-{version}'
        if source == 'registry+https://github.com/rust-lang/crates.io-index':
            filename = package + '.crate'
            url = f'https://static.crates.io/crates/{name}/{filename}'
            with archive(args.cargo_cache / filename, url, 'sha256', bytes.fromhex(checksum), args.offline) as tar:
                meta = tomllib.loads(tar.extractfile(package + '/Cargo.toml').read().decode())['package']
                if (meta['name'], meta['version']) != (name, version):
                    raise SystemExit(f'Unexpected crate identity: {package}')
                licence, docs = meta['license'], documents(tar)
        elif package == 'ptts-0.4.1' and source == f'git+https://github.com/gradium-ai/xn-ptts?rev={PTTS}#{PTTS}':
            licence = 'MIT OR Apache-2.0'
            docs = {'ptts-MIT.txt': (ROOT / 'licenses/ptts-MIT.txt').read_text()}
        elif package == 'pokka-core-1.0.2' and source is None:
            licence = 'Apache-2.0'
            docs = {'Pokka-ATTRIBUTION.md': (ROOT / 'licenses/Pokka-ATTRIBUTION.md').read_text()}
        else:
            raise SystemExit(f'Review new source: {package} {source}')
        add('Rust', package, licence, locks, docs)

    for path, p in sorted(json.loads((ROOT / NPM).read_bytes())['packages'].items()):
        if not path:
            continue
        name = path.split('node_modules/')[-1]
        package = name + '-' + p['version']
        url = p['resolved']
        if not url.startswith('https://registry.npmjs.org/') or not p['integrity'].startswith('sha512-'):
            raise SystemExit(f'Review npm source: {path}')
        digest = base64.b64decode(p['integrity'][7:], validate=True)
        h = digest.hex()
        cache = args.npm_cache / '_cacache/content-v2/sha512' / h[:2] / h[2:4] / h[4:]
        with archive(cache, url, 'sha512', digest, args.offline) as tar:
            manifest, = [f for f in tar.getnames() if f.count('/') == 1 and f.endswith('/package.json')]
            meta = json.load(tar.extractfile(manifest))
            if (meta['name'], meta['version'], meta['license']) != (name, p['version'], p['license']):
                raise SystemExit(f'Unexpected npm metadata: {path}')
            docs = documents(tar)
            if package == 'data-uri-to-buffer-4.0.1':
                readme = tar.extractfile('package/README.md').read().decode()
                docs['README.md'] = html.unescape(readme[readme.index('(The MIT License)'):])
            if name.startswith('@earendil-works/pi-') and p['version'] == '1.4.0':
                docs['Pi-MIT.txt'] = (ROOT / 'licenses/Pi-MIT.txt').read_text()
        add('npm', package, p['license'], [path], docs)
    if extras:
        raise SystemExit(f'Remove obsolete supplements: {list(extras)}')
    body = ('Heimdall dependency notices\n\n' + fingerprint() +
            '\nPackage | declared licence | lockfile or npm installation path\n'
            'Each bracketed identifier refers to a full text below. Identical texts appear once.\n\n' +
            '\n'.join(rows) + '\n\nFull texts\n' +
            ''.join(f'\n[{ref}]\n{text}\n' for ref, text in sorted(texts.items())))
    return ('SHA-256 of remaining file: ' + hashlib.sha256(body.encode()).hexdigest() + '\n' + body).encode()


def check(resources=None):
    data = (ROOT / OUTPUT).read_bytes()
    header, _, body = data.partition(b'\n')
    if (header != b'SHA-256 of remaining file: ' + hashlib.sha256(body).hexdigest().encode()
            or not body.startswith(('Heimdall dependency notices\n\n' + fingerprint()).encode())):
        raise SystemExit('Stale or damaged notices. Run python3 -I scripts/package_notices.py --write')
    if resources:
        copy = resources / OUTPUT
        if copy.is_symlink() or copy.read_bytes() != data:
            raise SystemExit(f'Incorrect bundled notices: {copy}')
    print("Package notices verified: %d Rust, %d npm" % (body.count(b"\nRust "), body.count(b"\nnpm ")))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--write', action='store_true')
    parser.add_argument('--offline', action='store_true', help='require cached archives when regenerating')
    parser.add_argument('--resources', type=Path)
    parser.add_argument('--cargo-cache', type=Path, default=Path(os.environ.get('CARGO_HOME', Path.home() / '.cargo'))
                        / 'registry/cache/index.crates.io-1949cf8c6b5b557f')
    parser.add_argument('--npm-cache', type=Path, default=Path(os.environ.get('npm_config_cache', Path.home() / '.npm')))
    args = parser.parse_args()
    if args.write:
        (ROOT / OUTPUT).write_bytes(generate(args))
    check(args.resources)
