"""Offline optional voice release assembler. Never downloads, installs or runs a payload."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import stat
import tempfile

from voice_pack import digest, inspect_pack, require

CATALOG = json.loads(Path(__file__).with_name("optional-voices.json").read_text())


def sources(name, converted=False):
    for group, info in CATALOG[name]["groups"].items():
        if converted and group == name:
            info = CATALOG[name]["local_conversion"]
        for path, (size, sha) in info["files"].items():
            yield group, path, size, sha


def audit(name, roots, converted=False):
    matched, missing, different = {}, [], []
    for group, rel, size, sha in sources(name, converted):
        key = ("weights" if group == name else "assets/" + group[6:]) + "/" + rel
        path = roots[group] / rel
        if not path.exists():
            missing.append(key)
        elif (not stat.S_ISREG(path.lstat().st_mode) or not path.resolve().is_relative_to(roots[group].resolve())
              or path.stat().st_size != size or digest(path) != sha):
            different.append(key)
        else:
            matched[key] = (path, sha)
    return matched, missing, different


def assemble(name, roots, runtime, notices, target):
    spec = CATALOG[name]
    require(not target.exists() and not target.is_symlink(), "destination must be new")
    for path, field in [(runtime, "approved_runtime_sha256"), (notices, "approved_notice_sha256")]:
        pin = spec[field]
        require(pin and stat.S_ISREG(path.lstat().st_mode) and digest(path) == pin, "unapproved " + field)
    files, missing, different = audit(name, roots)
    require(not missing and not different, "incomplete or changed snapshot")
    files["runtime"] = runtime, spec["approved_runtime_sha256"]
    files["NOTICE"] = notices, spec["approved_notice_sha256"]
    revision = spec["groups"][name]["revision"]
    identity = "heimdall." + name
    with tempfile.TemporaryDirectory(dir=target.parent) as temp:
        pack = Path(temp) / identity
        pack.mkdir()
        for rel, (src, sha) in files.items():
            dest = pack / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dest, follow_symlinks=False)
            require(stat.S_ISREG(dest.lstat().st_mode) and digest(dest) == sha, "copy changed")
            dest.chmod(0o700 if rel == "runtime" else 0o600)
        voice = dict(model=spec["model"], version=revision, kind="local", speakers=spec["speakers"],
                     cloning=spec["reference"] is not None, files={k:v[1] for k,v in files.items()})
        manifest = dict(schema=1, protocol=1, capability="speech", id=identity, title=spec["model"],
                        executable="runtime", assets=["voice.json"] + sorted(set(files)-{"runtime"}),
                        defaults={"speaker":spec["default"]})
        for rel, obj in [("manifest.json",manifest),("voice.json",voice)]:
            (pack / rel).write_text(json.dumps(obj, indent=2)+"\n")
        inspect_pack(pack)
        require(not target.exists() and not target.is_symlink(), "destination exists")
        pack.rename(target)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("name", choices=CATALOG)
    cli.add_argument("--root", action="append", required=True, metavar="GROUP=DIR")
    cli.add_argument("--check-conversion",action="store_true",help="verify local derivative bytes only, never assemble")
    cli.add_argument("--runtime", type=Path)
    cli.add_argument("--notices", type=Path)
    cli.add_argument("--output", type=Path)
    args = cli.parse_args()
    roots = {s.split("=",1)[0]:Path(s.split("=",1)[1]) for s in args.root}
    if set(roots) != set(CATALOG[args.name]["groups"]) or len(roots)!=len(args.root):
        cli.error("supply exactly one directory for each locked group")
    if args.check_conversion and (args.output or args.runtime or args.notices or "local_conversion" not in CATALOG[args.name]):
        cli.error("local conversion is audit-only and requires an exact conversion lock")
    if args.output or args.runtime or args.notices:
        if not all([args.output,args.runtime,args.notices]):
            cli.error("assemble requires --output, --runtime and --notices")
        assemble(args.name, roots, args.runtime, args.notices, args.output)
    else:
        matches, missing, changed = audit(args.name, roots,args.check_conversion)
        print(json.dumps(dict(matches=len(matches),missing=missing,different=changed)))
        raise SystemExit(1 if missing or changed else 0)
