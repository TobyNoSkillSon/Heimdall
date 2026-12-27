#!/usr/bin/env python3
"""Build the public download lock (Parakeet, Speakers, Decider V13 W8A8, MossFormer2, EmbeddingGemma 2).
Only the separator needs a network HEAD.
"""
import json, sys, urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / 'crates/app/src/model_downloads.lock.json'
SPEAKERS = [
    ('speakers/Nemotron-3-Diarization.q8_0.gguf', 'https://huggingface.co/nvidia/Nemotron-3-Diarization/resolve/f667ed73aee57d40cc39428eb768b4fd87a0a29e/Nemotron-3-Diarization.q8_0.gguf'),
    ('speakers/ReDimNet2B6.onnx', 'https://huggingface.co/soniqo/ReDimNet2-B6-ONNX-FP32/resolve/e911e3f063899805f3d94ee5d1db53fff8e9f3e8/ReDimNet2B6.onnx'),
]
DECIDER_V13_REV = '7f2d62a0d975c5d48d776f38f16c08ef6f7a9f0e'
DECIDER_V13_BASE = f'https://huggingface.co/Toby-NoSkillSon/heimdall-decider-v13/resolve/{DECIDER_V13_REV}/w8a8/'
DECIDER_V13_FILES = [
    ('calibration.json', '59d2de9cb9228d73f5c2edd71c816e703a555a2aca3bcff008be24b3b42ebf0f', 134),
    ('config.json', '47b40fd2e1df8299426dd5f4bb18c28f028cfafcb51b73645f83e596d187eb37', 1188),
    ('layout.json', '6a77f2c40d6bbb39dac5cc5b1d5af68f3498bebc9e512eaca512d67b79a91f87', 48241),
    ('manifest.json', '694a65816d95757e6350f76a6eb975a6ade58181db8f40b70d6fcc476ad28cf2', 565),
    ('tokenizer.json', '197d4cc5406ee12cc50c8b5511f2393cc32d9db321545979ce041c1199178356', 17525329),
    ('emb.bin', '503fbda4355a25d94329a4fa4fbcf2abd108c31a341c83007452e02b2f9b5c1a', 197120016),
    ('trunk.bin', '047d1cdd4f3e4eec512362f9cbf4d60cfd9af17743f20c3a32b7f7e5cf3936ba', 120493256),
]


def lock_rows(path, key='files'):
    return {r['path']: r for r in json.loads((ROOT / path).read_text())[key]}


def build():
    groups = []
    listen = lock_rows('crates/listen/scripts/models.lock.json')
    groups.append(dict(id='parakeet', title='Parakeet', files=[
        dict(path=p, url=r['url'], sha256=r['sha256'], bytes=r['size']) for p, r in listen.items() if p.startswith('parakeet-ultra/')]))
    # The speaker models: the URLs crates/speakers/scripts/fetch_models.py pins, the SHA-256s bundle_models.py ships.
    fetch = (ROOT / 'crates/speakers/scripts/fetch_models.py').read_text()
    bundle = (ROOT / 'scripts/bundle_models.py').read_text()
    rows = []
    for path, url in SPEAKERS:
        line = next(l for l in fetch.splitlines() if url in l)
        size, sha = int(line.split(',')[2]), line.split("'")[-2]
        assert sha in bundle, f'{path}: {sha} is not the bundled one'
        rows.append(dict(path=path, url=url, sha256=sha, bytes=size))
    groups.append(dict(id='speakers', title='Speakers', files=rows))
    # Decider V13 Step 3,600 INT8 W8A8 (Toby-NoSkillSon/heimdall-decider-v13, MIT, T=1.75, p_send_cutoff=0.33).
    groups.append(dict(id='decider-v13', title='Decider', files=[
        dict(path=f'decide/d1/mmbert-heimdall-v13/{name}', url=DECIDER_V13_BASE + name, sha256=sha, bytes=size)
        for name, sha, size in DECIDER_V13_FILES
    ]))
    # The night pass's and speech split's separator (docs/personal/night-pass.md): the revision docs/personal/night-pass.md names, the
    # SHA-256 scripts/extra-models.lock.json ships.
    night = {r['path']: r for r in json.loads((ROOT / 'scripts/extra-models.lock.json').read_text())}['night/model.int8.onnx']
    url = 'https://huggingface.co/ipsilondev/MossFormer2-SS-16K-ONNX/resolve/abd8b1268dfded6b0e972ddae4c2dd6a3faf4f8a/model.int8.onnx'
    with urllib.request.urlopen(urllib.request.Request(url, method='HEAD'), timeout=60) as r:
        size = int(r.headers['Content-Length'])
    groups.append(dict(id='night', title='MossFormer2', files=[dict(path='night/model.int8.onnx', url=url, sha256=night['sha256'], bytes=size)]))
    embedding = json.loads((ROOT / 'crates/archive/embedding/assets.lock.json').read_text())
    base = f"https://huggingface.co/{embedding['model_id']}/resolve/{embedding['revision']}/"
    # The weights last: the memory-search worker starts once model.safetensors is in place (archive/src/embedding.rs).
    rows = sorted(embedding['files'], key=lambda r: r['path'].endswith('model.safetensors'))
    groups.append(dict(id='embedding', title='EmbeddingGemma 2', files=[
        dict(path=r['path'], url=base + r['path'].removeprefix('embeddinggemma2/weights/'), sha256=r['sha256'], bytes=r['bytes']) for r in rows]))
    return dict(note='Written by scripts/downloads_lock.py; what the public edition downloads (docs/models.md).', groups=groups)


if __name__ == '__main__':
    text = json.dumps(build(), indent=1) + '\n'
    if '--check' in sys.argv:
        sys.exit(0 if OUT.is_file() and OUT.read_text() == text else 'model_downloads.lock.json is out of date')
    OUT.write_text(text)
    lock = json.loads(text)
    for g in lock['groups']:
        print(f"{g['id']}: {len(g['files'])} files, {sum(f['bytes'] for f in g['files'])} bytes")
