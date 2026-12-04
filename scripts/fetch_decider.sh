#!/usr/bin/env bash
# Downloads Decider V8 in 4-bit, the default decider, from Hugging Face into models/decide/d1/d1-2B-heimdall-v8-4bit/
# (about 1.4 GB) and checks every file against crates/decide/scripts/models.lock.json. Weights: LFM Open License v1.0.
# The app downloads the same files at Setup (crates/app/src/model_downloads.lock.json); this is for model tests.
set -euo pipefail
cd "$(dirname "$0")/.."
REPO="${HEIMDALL_DECIDER_REPO:-Toby-NoSkillSon/heimdall-d1-v8}"
REV="${HEIMDALL_DECIDER_REVISION:-f724f0e7fcb0df01222d7d5a961e4678e210ce8b}"
DEST=models/decide/d1/d1-2B-heimdall-v8-4bit
mkdir -p "$DEST"
fetch() { # <remote path> <local name>
  local url="https://huggingface.co/$REPO/resolve/$REV/$1"
  [[ -s "$DEST/$2" ]] || curl -fL --retry 3 -C - -o "$DEST/$2.part" "$url" && { [[ -s "$DEST/$2" ]] || mv "$DEST/$2.part" "$DEST/$2"; }
}
for f in config.json calibration.json model.safetensors; do fetch "int4/$f" "$f"; done
for f in tokenizer.json tokenizer_config.json; do fetch "$f" "$f"; done
python3 - "$DEST" <<'PY'
import hashlib, json, sys, pathlib
dest = pathlib.Path(sys.argv[1])
rows = [r for r in json.load(open('crates/decide/scripts/models.lock.json'))['files'] if r['path'].startswith('d1/d1-2B-heimdall-v8-4bit/')]
if not rows: sys.exit('no Decider V8 4-bit rows in crates/decide/scripts/models.lock.json')
bad = [r['path'] for r in rows if hashlib.sha256((dest / pathlib.Path(r['path']).name).read_bytes()).hexdigest() != r['sha256']]
sys.exit('checksum mismatch: ' + ', '.join(bad)) if bad else print(f'Decider V8 4-bit ready in {dest} ({len(rows)} files verified)')
PY
