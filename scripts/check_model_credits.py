"""Audit the assembled public Mac resources against the reviewed model inventories, offline."""
from pathlib import Path
import hashlib
import json
import sys

ROOT = Path(__file__).resolve().parents[1]
EDWIN = 'zUCxzrOrugTSis03'
TEXTS = ['Phonon-NOTICE.md', 'Apache-2.0.txt', 'Whisper-MIT.txt', 'SmartTurn-BSD-2-Clause.txt',
         'Silero-VAD-MIT.txt', 'OpenMDW-1.1.txt', 'ReDimNet-MIT.txt', 'CC-BY-4.0.txt',
         'parakeet.cpp-MIT.txt', 'MossFormer2-MIT.txt', 'EmbeddingGemma-Apache-2.0.txt',
         'LFM-Open-License-1.0.txt']
# Decimal sizes, locations and SHA-256 values reviewed together on 24 December (Decider V13 Step 3,600 W8A8).
REVIEWED = '40a1d21357e4cd827e774746d8c1775fdad70077c056e6601dc79f68cb6329ba'


def check(resources):
    problems = []
    copies = {name: ROOT/name for name in ['NOTICE', 'THIRD_PARTY_NOTICES.md']}
    copies.update({'licenses/'+name: ROOT/'licenses'/name for name in TEXTS})
    copies.update({
        'licenses/nemo-NOTICE.txt': ROOT/'crates/speakers/vendor/nemo-speech/NOTICE',
        'licenses/flexaudio-NOTICE.md': ROOT/'crates/capture/vendor/flexaudio/NOTICE.md',
        'model_downloads.lock.json': ROOT/'crates/app/src/model_downloads.lock.json',
    })
    for name, source in copies.items():
        path = resources/name
        if not path.is_file() or path.is_symlink() or not path.stat().st_size or path.read_bytes() != source.read_bytes():
            problems.append(f'Missing or changed public credit or inventory: {name}')
    lock = copies['model_downloads.lock.json'].read_bytes()
    if hashlib.sha256(lock).hexdigest() != REVIEWED:
        problems.append('Download inventory changed. Review sources, licences and Setup credits.')
    groups = json.loads(lock)['groups']
    if any('heimdall-d1-' in f['url'] for g in groups for f in g['files']):
        problems.append('Public release blocked: replace d1 V8/V6 with the reviewed V13 export and notices.')
    # Removing obsolete checkpoints does not make the remaining inventory shippable.
    if not any(g['id'] == 'decider-v13' and g['files'] for g in groups):
        problems.append('Public release blocked: missing reviewed V13 export and notices.')
    models = resources/'models'
    expected = {'config.json', 'tokenizer.json', 'model.q8.gguf', 'voices.json', f'voices/{EDWIN}.safetensors'}
    folder = models/'phonon-31m-en'
    if {p.relative_to(folder).as_posix() for p in folder.rglob('*') if p.is_file() or p.is_symlink()} != expected:
        problems.append('Public Phonon files must contain only the Q8 model, tokenizer, config, sheet and Edwin.')
    if (folder/'voices.json').is_file():
        sheet = json.loads((folder/'voices.json').read_bytes())
        if [(v['name'], v['id']) for v in sheet] != [('Edwin', EDWIN)]:
            problems.append('Public voice catalogue must contain only Edwin.')
    return problems


if __name__ == '__main__':
    errors = check(Path(sys.argv[1]))
    if errors:
        sys.exit('\n'.join(errors))
