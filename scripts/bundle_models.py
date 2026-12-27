#!/usr/bin/env python3
"""Copy only pinned runtime assets; never copy evaluation data or recordings.

Editions (docs/editions.md): `personal` (Toby's install) copies everything as before; `public` leaves out Drama 3 and
its Python runtime, and the Smart Turn model tuned on Toby's speech (the stock one ships in both).

The public edition also leaves out every model it downloads on first run (crates/app/src/model_downloads.lock.json,
docs/models.md): Parakeet, the speaker models, the decider's checkpoints, EmbeddingGemma 2's weights and the night
separator. It keeps the small models (Silero VAD, stock Smart Turn, Phonon S) and the helpers' runtimes (the decider's
MLX engine and metallib, the memory-search worker), which are code, not weights."""
import re
import argparse, ctypes, errno, hashlib, json, os, shutil, subprocess
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
ROOT = Path(__file__).resolve().parents[1]
_LIBC = ctypes.CDLL(None, use_errno=True)

def check_swift_notices(root, runtime):
    def version(packages):
        [pin] = [p for p in packages['pins'] if p['identity'] == 'mlx-swift']
        return pin['state']['version']

    resolved = version(json.loads((root / 'crates/archive/embedding/native/Package.resolved').read_text()))
    shipped = version(json.loads((runtime / 'source.json').read_text())['packages'])
    notices = (root / 'THIRD_PARTY_NOTICES.md').read_text()
    versions = re.findall(r'\bmlx-swift (\d+\.\d+\.\d+)\b', notices)
    if shipped != resolved or set(versions) != {resolved}:
        raise RuntimeError(f'mlx-swift mismatch: resolved {resolved}, runtime {shipped}, notices {versions}')


def digest(p):
    with p.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()

def digests(paths):
    """Hashes in parallel (hashlib releases the GIL): the 19.6 GB personal set is bound by the disk, not one core."""
    with ThreadPoolExecutor(8) as pool:
        return list(pool.map(digest, paths))

def place(source, target):
    """APFS clone (copy-on-write: nothing written, and later changes to the source never reach it); a plain copy where
    the volume cannot clone. Follows symlinks and replaces an existing target, like shutil.copy2."""
    if os.path.lexists(target):
        os.unlink(target)
    if _LIBC.clonefile(os.fsencode(source), os.fsencode(target), 0) != 0:
        error = ctypes.get_errno()
        if error not in (errno.ENOTSUP, errno.EXDEV):
            raise OSError(error, os.strerror(error), str(target))
        shutil.copy2(source, target)
    return target

def engine_sources(engine):
    return [engine/'Cargo.toml', engine/'Cargo.lock', *(engine/'src').rglob('*'),
            *(f for f in (engine/'vendor').rglob('*') if 'target' not in f.relative_to(engine).parts)]

def engine_is_current(binary, engine):
    """The Drama engine binary was built from the engine's current sources. The first time it is newer than every
    source file, a stamp beside it records the sources' content and the binary's hash; after that a checkout, rebase
    or merge that only touches mtimes still matches the stamp (cleanup 14 Nov, BLD-22). Never ship one older than its
    source (review 1 Nov)."""
    files = sorted(f for f in engine_sources(engine) if f.is_file())
    tree = hashlib.sha256()
    for f, sha in zip(files, digests(files)):
        tree.update(f'{f.relative_to(engine).as_posix()}\0{sha}\n'.encode())
    stamp_path = binary.with_name(binary.name + '.sources.json')
    stamp = dict(sources=tree.hexdigest(), binary=digest(binary))
    try:
        if json.loads(stamp_path.read_text()) == stamp:
            return True
    except (OSError, ValueError):
        pass
    if binary.stat().st_mtime < max(f.stat().st_mtime for f in files):
        return False
    stamp_path.write_text(json.dumps(stamp) + '\n')
    return True

def point_engine_at(drama3, model_path):
    """t3native: Heimdall T3's Drama 3 engine reads its weights from its own path (crates/app/t3native/drama3-model-path.txt), never the
    personal edition's. The staged file is a clone: it is replaced, so the source is never written through it."""
    target = drama3/'engine/model-path.txt'
    target.unlink()
    target.write_text(model_path.strip() + '\n')

EDWIN = 'zUCxzrOrugTSis03'


def public_phonon(assets, destination):
    """Derive a single-preset catalogue only from the verified upstream sheet."""
    pinned = {r['file']: r['sha256'] for r in assets}
    sheet = (ROOT/'models/phonon-31m-en/voices.json').read_bytes()
    if hashlib.sha256(sheet).hexdigest() != pinned['voices.json']:
        raise RuntimeError('Changed Phonon catalogue')
    voices = [v for v in json.loads(sheet) if v['id'] == EDWIN]
    if len(voices) != 1 or voices[0]['name'] != 'Edwin':
        raise RuntimeError('Missing or ambiguous Edwin preset')
    path = destination/'phonon-31m-en/voices.json'
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(voices, indent=2) + '\n')
    files = ['config.json', 'tokenizer.json', 'model.q8.gguf', f'voices/{EDWIN}.safetensors']
    return [('phonon-31m-en/'+f, pinned[f]) for f in files], dict(
        path='phonon-31m-en/voices.json', bytes=path.stat().st_size, source_sha256=digest(path))


def stage(destination, edition='personal'):
    public = edition == 'public'
    destination.mkdir(parents=True, exist_ok=True)
    entries = []
    listen = json.loads((ROOT/'crates/listen/scripts/models.lock.json').read_text())
    downloaded = {f['path'] for g in json.loads((ROOT/'crates/app/src/model_downloads.lock.json').read_text())['groups'] for f in g['files']}
    # Decider V13 mmBERT W8A8 (runtime-v13.lock.json): personal/t3 ships both the native engine and its weights;
    # public ships only the native engine (weights download on first run via model_downloads.lock.json).
    # Legacy v6-v10 weights remain on disk in models/decide/d1/ for experiments/rollbacks but are never bundled.
    for row in json.loads((ROOT/'crates/decide/scripts/runtime-v13.lock.json').read_text())['files']:
        rel = 'decide/' + row['path']
        if public and rel in downloaded:
            continue
        entries.append((rel, row['sha256']))
    for row in listen['files']:
        if public and row['path'] in downloaded:
            continue
        entries.append((row['path'], row['sha256']))
    # Phonon S (night 1022 menu): model, tokenizer, the 37 English voice presets and their list (fetch_phonon.py).
    phonon = json.loads((ROOT/'crates/speak/scripts/phonon.lock.json').read_text())
    if public:
        selected, catalogue = public_phonon(phonon['assets'], destination)
        entries.extend(selected)
    for row in phonon['assets'] if not public else []:
        entries.append(('phonon-31m-en/'+row['file'], row['sha256']))
    entries.extend([] if public else [
        ('speakers/Nemotron-3-Diarization.q8_0.gguf', '08456d9e22cd9a323c0364d98375f3746d6e68507ebb705cd46438c534c7a3a1'),
        ('speakers/ReDimNet2B6.onnx', 'd960e9f713eaba712f44498e82221b6fc12fcd7eaacd367c9eac45d3a6ce59ec'),
    ])
    # Memory search's reranker, Qwen3-Reranker-0.6B rev e61197ed (BF16, 1.19 GB; docs/models.md): personal only until
    # Toby decides how the public edition gets it (search falls back to embedding order without it).
    for row in json.loads((ROOT/'scripts/extra-models.lock.json').read_text()):
        if not (public and (row['path'] in downloaded or row.get('personal_only'))):
            entries.append((row['path'], row['sha256']))
    embedding=json.loads((ROOT/'crates/archive/embedding/assets.lock.json').read_text())
    runtime_tree=hashlib.sha256();runtime_rows=[]
    runtime = ROOT / 'models' / embedding.get('runtime_directory', 'embeddinggemma2/runtime')
    check_swift_notices(ROOT, runtime)
    runtime_files=[file for file in sorted(runtime.rglob('*'))
                   if file.is_file() and '__pycache__' not in file.parts and '.cache' not in file.parts]
    for file, sha in zip(runtime_files, digests(runtime_files)):
        relative=file.relative_to(ROOT/'models').as_posix()
        runtime_tree.update((relative+'\0'+sha+'\n').encode());runtime_rows.append((relative,sha))
    if runtime_tree.hexdigest()!=embedding['runtime_tree_sha256'] or len(runtime_rows)!=embedding['runtime_files']:
        raise RuntimeError('Missing or changed embedding runtime')
    entries.extend(runtime_rows)
    for row in embedding['files'] if not public else []:
        entries.append((row['path'],row['sha256']))
    # Engine/decider activate these local exports only as complete model-policy pairs.
    # Preserve the exact development runtime selection in the bundled resource root.
    # Training checkpoints, corpus and receipts are deliberately excluded.
    for pair in [('smart-turn/toby-turn.onnx','smart-turn/toby-policy.json')] if not public else []:
        present=[(ROOT/'models'/relative).is_file() for relative in pair]
        if any(present) and not all(present):
            raise RuntimeError('Incomplete active runtime model/policy pair: '+str(pair))
        if all(present):
            entries.extend((relative,digest(ROOT/'models'/relative)) for relative in pair)
    # Smart Turn defaults to FP16 Metal; its derived assets are hash-locked to the ONNX
    # at load time, so ship them with the tuned pair or the app would run on CPU.
    if not public and (ROOT/'models/smart-turn/toby-turn.onnx').is_file():
        for relative in ['smart-turn/toby-turn.metal.json','smart-turn/toby-turn.metal.bin']:
            if not (ROOT/'models'/relative).is_file():
                raise RuntimeError('Missing Smart Turn Metal asset: '+relative)
            entries.append((relative,digest(ROOT/'models'/relative)))
    # The Python closure is sealed by the same manifest/signing path as other helpers.
    # Development-only interpreter and 23.8 GB weights never enter the app.
    manifest=[catalogue] if public else []
    if not public:
        import drama3_prepare
        staged=drama3_prepare.ensure_prepared(ROOT/'lab/drama3',ROOT/'target/drama3-prepared',
            force=os.environ.get('HEIMDALL_DRAMA3_PREPARE')=='rebuild')
        shutil.copytree(staged,destination/'drama3',ignore=shutil.ignore_patterns('preparation.json'),copy_function=place)
        # The sidecar runs under Heimdall's name, so Activity Monitor lists Drama 3's memory as Heimdall's and not as
        # "python3" (crates/speak/src/drama3.rs `SIDECAR_PROCESS`): the same interpreter, linked beside it.
        python=destination/'drama3/runtime/bin/python3'
        os.link(python,python.with_name('Heimdall Drama 3'))
        if edition == 't3':   # ---- t3native ---- the personal models, Heimdall T3's own weights path
            point_engine_at(destination/'drama3', (ROOT/'crates/app/t3native/drama3-model-path.txt').read_text())
        # The Rust Drama engine (crates/drama-engine), the default when bundled (HEIMDALL_DRAMA3_ENGINE=python keeps
        # the Python worker, which also takes over if it fails to start); it links the
        # runtime's own libmlx (rpath @executable_path/../runtime/...). The personal build refuses to ship without it
        # (night 4 Nov: a cleanup had deleted the engine build, the bundle skipped it silently and Jarvis fell back to
        # Python); HEIMDALL_DRAMA3_ENGINE=python bundles the Python worker alone on purpose.
        rust=ROOT/'crates/drama-engine/target/release/heimdall-drama3-engine'
        if not rust.is_file() and os.environ.get('HEIMDALL_DRAMA3_ENGINE')!='python':
            raise SystemExit(f'{rust} is missing: build it (cd crates/drama-engine && cargo build --release), '
                             'or set HEIMDALL_DRAMA3_ENGINE=python to ship the Python worker alone')
        if rust.is_file():
            if not engine_is_current(rust, ROOT/'crates/drama-engine'):
                raise SystemExit(f'{rust} is older than crates/drama-engine: rebuild it (cargo build --release there)')
            (destination/'drama3/rust').mkdir()
            place(rust,destination/'drama3/rust/Heimdall Drama 3')
        files=[p for p in sorted((destination/'drama3').rglob('*')) if p.is_file()]
        if edition == 't3':
            mini=destination/'jarvis-mini'
            assets=ROOT/'models/jarvis-mini'
            for rel in ('LICENSE','_tiktoken.cpython-312-darwin.so','special_tokens.json','tokenizer.tiktoken',
                        'kept_vocab.npy','jarvis_mini_metal_i8.npz','dac_decoder_post_i8.safetensors'):
                (mini/rel).parent.mkdir(parents=True,exist_ok=True)
                place(assets/rel,mini/rel)
            # Build Metal kernels & dylibs from tracked sources so bundles never ship stale binaries.
            subprocess.check_call(['/bin/zsh', str(ROOT/'crates/speak/mini/metal/build.sh'), str(mini/'metal')])
            for name in ('engine.py','s1_tokenizer.py','dac.py','codec.py'):
                place(ROOT/'crates/speak/mini'/name,mini/name)
            binary=python.with_name('Mini Jarvis Engine')
            place(python,binary)
            files.extend([binary]+[p for p in sorted(mini.rglob('*')) if p.is_file()])
        manifest=[dict(path=p.relative_to(destination).as_posix(),bytes=p.stat().st_size,source_sha256=sha)
                  for p, sha in zip(files, digests(files))]
    # Clone each asset, then hash the staged copy itself once: it is what ships, and a clone cannot change afterwards.
    targets=[]
    for relative, _ in entries:
        source=ROOT/'models'/relative
        if not source.is_file():
            raise RuntimeError('Missing or changed runtime asset: '+relative)
        target=destination/relative
        target.parent.mkdir(parents=True, exist_ok=True)
        targets.append(place(source,target))
    for (relative, expected), target, sha in zip(entries, targets, digests(targets)):
        if sha!=expected:
            raise RuntimeError(('Missing or changed runtime asset: ' if digest(ROOT/'models'/relative)!=expected
                                else 'Copy verification failed: ')+relative)
        manifest.append(dict(path=relative,bytes=target.stat().st_size,source_sha256=expected))
    if public:
        expected = {r['path'] for r in manifest}
        actual = {f.relative_to(destination).as_posix() for f in destination.rglob('*') if f.is_file() or f.is_symlink()}
        if actual != expected or any(p.startswith('gaze/') for p in actual):
            raise RuntimeError('Unexpected public model files: '+str(sorted(actual ^ expected)))
    (destination/'manifest.json').write_text(json.dumps(manifest,indent=2)+'\n')
    print(f'Bundled {len(manifest)} {edition} runtime assets; {sum(r["bytes"] for r in manifest)} bytes; no corpus/QA files')

if __name__=='__main__':
    p=argparse.ArgumentParser();p.add_argument('destination',type=Path)
    p.add_argument('--edition',choices=['public','personal','t3'],default='personal');a=p.parse_args();stage(a.destination,a.edition)
