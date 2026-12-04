#!/usr/bin/env python3
"""Which files under models/ the installed app's bundle pins (scripts/bundle_models.py ships them, hash-checked).

30 Nov 2026: a disk cleanup deleted Decider V5 and V6 from models/ ("version 7 is live; also bundled inside the
installed app"), but V5 is the shipped decider and the next bundle could not be built. Nothing pinned here may be
deleted, whatever another model's status: check before any cleanup of models/.

    scripts/pinned_models.py                 every pinned path, one per line (personal and t3 editions)
    scripts/pinned_models.py --check PATH... exit 1 and name the pinned files when PATH (a file or folder, absolute
                                             or under models/) holds any; exit 0 when it holds none
    scripts/pinned_models.py --mark          write PINNED-BY-HEIMDALL-BUNDLE.txt into each folder of models/ that holds
                                             pinned files, naming them and this script

Reads the same lock files as bundle_models.py's stage(); a new lock row there belongs here too
(scripts/test_pinned_models.py compares the two)."""
import json, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MODELS = ROOT / 'models'
MARKER = 'PINNED-BY-HEIMDALL-BUNDLE.txt'


def pinned(root=ROOT):
    """The models/-relative paths the personal and t3 bundles ship (the public edition ships a subset)."""
    read = lambda p: json.loads((root / p).read_text())
    out = [r['path'] for r in read('crates/listen/scripts/models.lock.json')['files']]
    out += ['supertonic-3/' + r['file'] for r in read('crates/speak/scripts/models.lock.json')['assets']]
    out += ['phonon-31m-en/' + r['file'] for r in read('crates/speak/scripts/phonon.lock.json')['assets']]
    out += ['decide/' + r['path'] for r in read('crates/decide/scripts/models.lock.json')['files']
            if r['path'].startswith('d1/') and r.get('bundle', True)]
    runtime = read('crates/decide/scripts/runtime.lock.json')
    if runtime.get('bundle', True):
        out.append('decide/' + runtime['path'])
    out += ['decide/' + r['path'] for r in read('crates/decide/scripts/runtime-v5.lock.json')['files'] if r.get('bundle', True)]
    out += ['speakers/Nemotron-3-Diarization.q8_0.gguf', 'speakers/ReDimNet2B6.onnx']
    out += [r['path'] for r in read('scripts/extra-models.lock.json')]
    embedding = read('crates/archive/embedding/assets.lock.json')
    out.append(embedding.get('runtime_directory', 'embeddinggemma2/runtime') + '/')
    out += [r['path'] for r in embedding['files']]
    out += ['smart-turn/owner-turn.onnx', 'smart-turn/owner-policy.json', 'smart-turn/owner-turn.metal.json', 'smart-turn/owner-turn.metal.bin']
    return sorted(set(out))


def holds(path, pins):
    """The pinned paths lying at or under `path` (models/-relative, or absolute under models/)."""
    p = Path(path)
    if p.is_absolute():
        try:
            p = p.resolve().relative_to(MODELS.resolve())
        except ValueError:
            try:
                p = p.relative_to(MODELS)
            except ValueError:
                return []
    rel = p.as_posix().strip('/')
    if rel in ('', '.'):
        return list(pins)
    return [x for x in pins if x.rstrip('/') == rel or x.startswith(rel + '/') or rel.startswith(x.rstrip('/') + '/') and x.endswith('/')]


def mark(pins, models=MODELS):
    folders = {}
    for x in pins:
        folder = x.rstrip('/').rsplit('/', 1)[0] if '/' in x.rstrip('/') else ''
        folders.setdefault(folder, []).append(x)
    written = 0
    for folder, files in folders.items():
        d = models / folder
        if not d.is_dir():
            continue
        (d / MARKER).write_text('Pinned by Heimdall\'s app bundle (scripts/bundle_models.py): do not delete these, '
                                'whatever the status of other model versions.\nCheck first: scripts/pinned_models.py --check <path>\n\n'
                                + '\n'.join(files) + '\n')
        written += 1
    return written


def main(argv):
    pins = pinned()
    if argv[:1] == ['--check']:
        hit = sorted({h for path in argv[1:] for h in holds(path, pins)})
        for h in hit:
            print('pinned: ' + h)
        return 1 if hit else 0
    if argv[:1] == ['--mark']:
        print(f'marked {mark(pins)} folders')
        return 0
    print('\n'.join(pins))
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
