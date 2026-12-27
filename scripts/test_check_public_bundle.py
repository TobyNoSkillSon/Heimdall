#!/usr/bin/env python3
"""check_public_bundle.py refuses a public bundle naming the build machine's home folder (VM finding P-03, 28 Oct) and
accepts one that names only remapped /build paths. No real bundle needed: a tiny fake one in a temp folder."""
import importlib.util, plistlib, sys, tempfile
from pathlib import Path

spec = importlib.util.spec_from_file_location('cpb', Path(__file__).with_name('check_public_bundle.py'))
cpb = importlib.util.module_from_spec(spec); spec.loader.exec_module(cpb)

with tempfile.TemporaryDirectory() as t:
    app = Path(t) / 'Heimdall Alpha.app'
    (app / 'Contents/Resources').mkdir(parents=True)
    (app / 'Contents/Info.plist').write_bytes(plistlib.dumps({'HeimdallEdition': 'public', 'HeimdallAgent': 'relay'}))
    note = app / 'Contents/Resources/note.txt'
    note.write_text('panicked at /build/.cargo/registry/src/x.rs\n')
    problems, report = cpb.check(app, builder_home='/Users/builder')
    assert not problems and report['builder_home_files'] == 0, problems
    binary = app / 'Contents/MacOS/Heimdall'
    binary.parent.mkdir()
    binary.write_bytes(b'https://github.com/TobyNoSkillSon/Heimdall/releases')
    assert not cpb.check(app)[0]
    binary.write_bytes(binary.read_bytes() + b'\0Toby')
    assert 'personal owner label in Heimdall' in cpb.check(app)[0]
    binary.unlink()
    note.write_text('panicked at /Users/builder/Projects/x/src/main.rs\n')
    problems, report = cpb.check(app, builder_home='/Users/builder')
    assert report['builder_home_files'] == 1 and any('names the build machine' in p for p in problems), problems
    # Another user's home (a third-party build machine) is counted, not failed.
    # Review 1203 #2: the owner's archive tool is refused anywhere in the bundle.
    note.write_text('verifier: System/bin/vault-archive\n')
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert any("owner's archive tool" in p for p in problems), problems
    note.write_text('/Users/runner/work/ort/x.c\n')
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert not problems, problems
    # A half-remapped path keeps the checkout's folders under the home: refused when the source root is given.
    note.write_text('/build/Projects/x/crates/a.rs\n')
    problems, _ = cpb.check(app, builder_home='/Users/builder', source_root='/Users/builder/Projects/x')
    assert any('names the build machine' in p for p in problems), problems
    note.write_text('/build/heimdall/crates/a.rs\n')
    problems, _ = cpb.check(app, builder_home='/Users/builder', source_root='/Users/builder/Projects/x')
    assert not problems, problems
    # The public/private split: a bundled skill must declare `class: public`, and no private folder may be inside.
    note.write_text('fine\n')
    skill = app / 'Contents/Resources/skills/public/models'
    skill.mkdir(parents=True)
    (skill / 'SKILL.md').write_text('---\nname: models\ndescription: Pick one. Use when asked.\nmetadata:\n  class: public\n---\n')
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert not problems, problems
    (skill / 'SKILL.md').write_text('---\nname: models\ndescription: Pick one. Use when asked.\nmetadata:\n  class: private\n---\n')
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert any('a private-class skill in a public place' in p for p in problems), problems
    (skill / 'SKILL.md').write_text('---\nname: models\ndescription: Pick one. Use when asked.\n---\n')
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert any('no class' in p for p in problems), problems
    (skill / 'SKILL.md').write_text('---\nname: models\ndescription: Pick one. Use when asked.\nmetadata:\n  class: public\n---\n')
    own = app / 'Contents/Resources/skills/heimdall/night'
    own.mkdir(parents=True)
    (own / 'SKILL.md').write_text('---\nname: night\ndescription: Mine. Use at night.\nmetadata:\n  class: public\n---\n')
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert any('private path in the tree' in p and 'skills/heimdall' in p for p in problems), problems
    import shutil
    shutil.rmtree(app / 'Contents/Resources/skills/heimdall')
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert not problems, problems
    # Camera and gaze (night 1120): a public bundle asking for the camera, or shipping the gaze model, is refused.
    (app / 'Contents/Info.plist').write_bytes(plistlib.dumps({'HeimdallEdition': 'public', 'HeimdallAgent': 'relay', 'NSCameraUsageDescription': 'x'}))
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert any('asks for the camera' in p for p in problems), problems
    (app / 'Contents/Info.plist').write_bytes(plistlib.dumps({'HeimdallEdition': 'public', 'HeimdallAgent': 'relay'}))
    gaze = app / 'Contents/Resources/models/gaze/blazegaze.mlmodelc'
    gaze.mkdir(parents=True)
    (gaze / 'model.mil').write_text('x')
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert problems and any('gaze' in p for p in problems), problems
    shutil.rmtree(app / 'Contents/Resources/models/gaze')
    # night1201 gaze-ane: the 16-bit twins (round 5 on the Neural Engine) are refused the same way.
    twin = app / 'Contents/Resources/models/gaze/unigaze-toby5-fp16.mlmodelc/weights'
    twin.mkdir(parents=True)
    (twin / 'weight.bin').write_text('x')
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert problems and any('gaze' in p for p in problems), problems
    shutil.rmtree(app / 'Contents/Resources/models/gaze')
    # day1202 gaze-r6: round 6 (16 bits only) and its marker are refused the same way.
    for f in ('unigaze-toby6-fp16.mlmodelc/weights/weight.bin', 'unigaze-toby6-alone.txt'):
        six = app / 'Contents/Resources/models/gaze' / f
        six.parent.mkdir(parents=True, exist_ok=True)
        six.write_text('x')
        problems, _ = cpb.check(app, builder_home='/Users/builder')
        assert problems and any('gaze' in p for p in problems), (f, problems)
        shutil.rmtree(app / 'Contents/Resources/models/gaze')
    # Quoted voices (docs/personal/quoted-voices.md): no person's reference clip and no codes made from one; Phonon's
    # own `voices` presets (no transcripts beside them) stay allowed.
    phonon = app / 'Contents/Resources/models/phonon-31m-en/voices'
    phonon.mkdir(parents=True)
    (phonon / 'preset.safetensors').write_text('x')
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert not problems, problems
    store = app / 'Contents/Resources/voices/someone'
    store.mkdir(parents=True)
    (store / 'calm.wav').write_text('x')
    (store / 'calm.txt').write_text('words')
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert any('quoted voice' in p and 'calm.wav' in p for p in problems), problems
    shutil.rmtree(app / 'Contents/Resources/voices')
    (phonon / 'x.codes.safetensors').write_text('x')
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert any('quoted voice' in p for p in problems), problems
    (phonon / 'x.codes.safetensors').unlink()
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert not problems, problems
    # Foster item 11 (3 Dec): the speaker tests' AMI meeting and its references never ship.
    speakers = app / 'Contents/Resources/models/speakers'
    speakers.mkdir(parents=True)
    (speakers / 'ReDimNet2B6.onnx').write_text('x')
    problems, _ = cpb.check(app, builder_home='/Users/builder')
    assert not problems, problems
    for name in ('ES2004a.Array1-01.wav', 'ami-480.wav', 'ES2004a.rttm', 'ES2004a-forced.rttm'):
        (speakers / name).write_text('x')
        problems, _ = cpb.check(app, builder_home='/Users/builder')
        assert any('speaker test data' in p and name in p for p in problems), (name, problems)
        (speakers / name).unlink()
print('check_public_bundle: 21 cases ok')

# ---- public-t3 (t3pub/edition, 28 Nov) ---- The relay-only public edition carries no built-in agent or engine;
# --legacy-agent checks the alpha.2 shape. Each case on a fresh fake bundle.
def fake(agent, extra=()):
    t = tempfile.mkdtemp()
    app = Path(t) / 'Heimdall Alpha.app'
    (app / 'Contents/Resources').mkdir(parents=True)
    info = {'HeimdallEdition': 'public'} | ({'HeimdallAgent': agent} if agent else {})
    (app / 'Contents/Info.plist').write_bytes(plistlib.dumps(info))
    for f in extra:
        (app / f).parent.mkdir(parents=True, exist_ok=True); (app / f).write_text('x\n')
    return app
problems, report = cpb.check(fake('relay'), builder_home='/Users/builder')
assert not problems and report['agent'] == 'relay', problems
for f in ['Contents/Resources/agent-runtime/node/bin/node', 'Contents/Resources/agent-runtime/pi/package.json',
          'Contents/MacOS/heimdall-splash', 'Contents/Resources/splash/engine/splash.metallib',
          'Contents/Resources/inference-engine.json', 'Contents/Resources/x/node']:
    problems, _ = cpb.check(fake('relay', [f]), builder_home='/Users/builder')
    assert any('built-in agent or engine file' in p for p in problems), (f, problems)
for agent in (None, 'builtin'):
    problems, _ = cpb.check(fake(agent), builder_home='/Users/builder')
    assert any('HeimdallAgent' in p for p in problems), (agent, problems)
problems, _ = cpb.check(fake('builtin', ['Contents/Resources/agent-runtime/node/bin/node']), builder_home='/Users/builder', legacy_agent=True)
assert not problems, problems
problems, _ = cpb.check(fake('relay'), builder_home='/Users/builder', legacy_agent=True)
assert any('--legacy-agent expects builtin' in p for p in problems), problems
print('relay-only public bundle rule: ok')
