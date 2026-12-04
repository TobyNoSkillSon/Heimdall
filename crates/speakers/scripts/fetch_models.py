#!/usr/bin/env python3
"""Pinned, hash-checked downloads into models/speakers/. No auth or permission APIs. <= 150 MB per asset.

    python3 crates/speakers/scripts/fetch_models.py               the speaker models only (what a build bundles)
    python3 crates/speakers/scripts/fetch_models.py --test-data   also the AMI meeting ES2004a (33.6 MB), its two
                                                                  RTTMs and the 480 s test clip ami-480.wav (needs ffmpeg)
    python3 crates/speakers/scripts/fetch_models.py --verify-only  fetch and check the files, cut no clip

The meeting audio and its references are test and scoring data, never a model: a build or a user download needs only
MODELS (Morgan item 11, 3 Dec: a source build left "30 megabytes of people talking" in models/speakers/). The app
bundle never carries them (scripts/bundle_models.py lists its speaker files by name)."""
import hashlib, json, shutil, subprocess, sys, urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
OUT = ROOT / 'models/speakers'
# One row per line, (name, url, bytes, sha256): scripts/downloads_lock.py reads the model rows by their URL.
MODELS = [
('Nemotron-3-Diarization.q8_0.gguf', 'https://huggingface.co/nvidia/Nemotron-3-Diarization/resolve/f667ed73aee57d40cc39428eb768b4fd87a0a29e/Nemotron-3-Diarization.q8_0.gguf', 107012128, '08456d9e22cd9a323c0364d98375f3746d6e68507ebb705cd46438c534c7a3a1'),
('ReDimNet2B6.onnx', 'https://huggingface.co/soniqo/ReDimNet2-B6-ONNX-FP32/resolve/e911e3f063899805f3d94ee5d1db53fff8e9f3e8/ReDimNet2B6.onnx', 51223453, 'd960e9f713eaba712f44498e82221b6fc12fcd7eaacd367c9eac45d3a6ce59ec'),
('redimnet-config.json', 'https://huggingface.co/soniqo/ReDimNet2-B6-ONNX-FP32/resolve/e911e3f063899805f3d94ee5d1db53fff8e9f3e8/config.json', 1033, '703376f40fc66686fb6bf729aa504a964a955742202d449a95c9db9595c523cc'),
]
# The speaker tests' and scoring's public meeting (AMI ES2004a, Array1-01) with manual and forced-alignment references.
TEST_DATA = [
('ES2004a.Array1-01.wav', 'https://groups.inf.ed.ac.uk/ami/AMICorpusMirror/amicorpus/ES2004a/audio/ES2004a.Array1-01.wav', 33579394, '6936edac5d0904fc5c4ab175546c5cc5366601fdc1b1e5183a6ea2c10f05d150'),
('ES2004a.rttm', 'https://raw.githubusercontent.com/pyannote/AMI-diarization-setup/67c2d539286e89f68952d5dcf83912bd9f01dfae/only_words/rttms/test/ES2004a.rttm', 14796, '9869c6146c2fd9595403edb36c2caeda65c12ffa2c0af4ce48d6814b673fd5a9'),
('ES2004a-forced.rttm', 'https://raw.githubusercontent.com/nttcslab-sp/diar-forced-alignment/9527b7c64846fb38316a610f32e9d3466bd6d8b7/AMI/test/ES2004a.rttm', 34230, '3ed314bb088e11a2a53f6eb1a8ed3876f6ae6f3f92d3340640baabac90167c98'),
]
CLIP = 'ami-480.wav'
LIMIT = 150_000_000


def wanted(argv):
    """The rows this run fetches: the models, plus the test data when asked for."""
    return MODELS + (TEST_DATA if '--test-data' in argv else [])


def download(url, path):
    temp = path.with_suffix(path.suffix + '.part')
    with urllib.request.urlopen(url, timeout=90) as r, temp.open('wb') as f:
        n = 0
        while b := r.read(1024 * 1024):
            n += len(b)
            if n > LIMIT:
                raise RuntimeError('asset exceeds bounded size')
            f.write(b)
    temp.replace(path)


def fetch(rows, out):
    receipts = []
    for name, url, size, sha in rows:
        p = out / name
        if not p.exists():
            download(url, p)
        actual = hashlib.sha256(p.read_bytes()).hexdigest()
        if size is not None and p.stat().st_size != size:
            raise RuntimeError('size mismatch ' + name)
        if sha is not None and actual != sha:
            raise RuntimeError('digest mismatch ' + name)
        receipts.append(dict(path=name, url=url, bytes=p.stat().st_size, sha256=actual))
        print(name, p.stat().st_size, flush=True)
    return receipts


def cut_clip(out):
    """First 480 s of the public four-speaker SDM meeting, mono, 16 kHz. No packet loss simulation."""
    if not shutil.which('ffmpeg'):
        raise SystemExit('ffmpeg is needed to cut the speaker tests\' meeting clip (brew install ffmpeg), then run this again')
    subprocess.run(['ffmpeg', '-hide_banner', '-loglevel', 'error', '-y', '-i', str(out / 'ES2004a.Array1-01.wav'),
                    '-t', '480', '-ac', '1', '-ar', '16000', str(out / CLIP)], check=True, timeout=30)


def main(argv, out=OUT):
    out.mkdir(parents=True, exist_ok=True)
    (out / 'downloads.json').write_text(json.dumps(fetch(wanted(argv), out), indent=2) + '\n')
    if '--test-data' in argv and '--verify-only' not in argv:
        cut_clip(out)
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
