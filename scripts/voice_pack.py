"""Manage local, single-model speech packages. Never execute a package or grant trust."""
import argparse
import ctypes
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time


def require(ok, message):
    if not ok:
        raise ValueError(message)


def identifier(name):
    require(isinstance(name, str) and re.fullmatch(r"[a-z0-9][a-z0-9._-]{0,63}", name),
            "invalid voice package ID")
    return name


def read_object(path):
    def unique(pairs):
        obj = dict(pairs)
        require(len(obj) == len(pairs), "duplicate JSON key")
        return obj
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_size <= 65536, "invalid metadata")
    obj = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique,
                     parse_constant=lambda _: require(False, "invalid number"))
    require(isinstance(obj, dict), "expected JSON object")
    return obj


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(chunk)
    return result.hexdigest()


def inspect_pack(folder):
    require(stat.S_ISDIR(folder.lstat().st_mode), "expected package directory")
    m = read_object(folder / "manifest.json")
    v = read_object(folder / "voice.json")
    identifier(m["id"])
    require(m["capability"] == "speech" and type(m["schema"]) is int and m["schema"] == 1
            and type(m["protocol"]) is int and m["protocol"] == 1 and "builtin" not in m
            and isinstance(m["defaults"], dict), "expected external speech v1 manifest")
    for value in (m["title"], v["model"], v["version"]):
        require(isinstance(value, str) and value.strip() and value.isprintable()
                and len(value) <= 80, "invalid title, model or version")
    require(v["kind"] in ("local", "remote", "service") and type(v["cloning"]) is bool,
            "invalid pack kind or cloning flag")
    speakers = v["speakers"]
    require(isinstance(speakers, list) and speakers and all(
        isinstance(s, str) and s.strip() and len(s) <= 64 and s.isprintable()
        and "/" not in s and "\\" not in s for s in speakers)
        and len(set(speakers)) == len(speakers), "invalid speakers")
    if v["kind"] == "local":
        require(len(speakers) <= 512 and all(
            len(label.encode()) <= 64 and label == label.strip()
            and all(c.isalnum() or c in " ._()-" for c in label)
            for label in [v["model"], v["version"], *speakers]), "invalid Setup label")
    require(m["defaults"].get("speaker", speakers[0]) in speakers, "unknown speaker")
    assets = m["assets"]
    require(isinstance(assets, list) and "voice.json" in assets and len(assets) <= 256,
            "declare voice.json and all data assets")
    names = ["manifest.json", m["executable"], *assets]
    for name in names:
        require(isinstance(name, str) and all(re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]*", part)
                for part in name.split("/")), "unsafe filename")
    require(len(set(n.lower() for n in names)) == len(names), "duplicate filename")
    payload = set(names) - {"manifest.json", "voice.json"}
    require(isinstance(v["files"], dict) and set(v["files"]) == payload, "incomplete hashes")
    seen = set()
    total = 0
    for path in folder.rglob("*"):
        rel = path.relative_to(folder).as_posix()
        info = path.lstat()
        if stat.S_ISDIR(info.st_mode):
            require(any(n.startswith(rel + "/") for n in names), "unexpected folder")
            continue
        require(rel in names and stat.S_ISREG(info.st_mode) and info.st_nlink == 1,
                "unexpected file, link or device")
        runtime = rel == m["executable"]
        require(bool(info.st_mode & 0o111) == runtime and not info.st_mode & 0o6000,
                "only runtime must be executable")
        total += info.st_size
        require(0 < info.st_size <= (512 << 20 if runtime else 64 << 30)
                and total <= 256 << 30, "invalid package size")
        if rel in payload:
            require(digest(path) == v["files"][rel], "SHA-256 mismatch for " + rel)
        seen.add(rel)
    require(seen == set(names), "missing file")
    return m, v


def directory(path):
    path.mkdir(mode=0o700, exist_ok=True)
    require(stat.S_ISDIR(path.lstat().st_mode), "unsafe catalog directory")
    return path


def exchange(a, b):
    # Both directories remain recoverable even if the updater dies mid-operation.
    libc = ctypes.CDLL(None, use_errno=True)
    if sys.platform == "darwin":
        rc = libc.renamex_np(os.fsencode(a), os.fsencode(b), 2)  # RENAME_SWAP
    else:
        rc = libc.renameat2(-100, os.fsencode(a), -100, os.fsencode(b), 2)
    if rc:
        raise OSError(ctypes.get_errno(), "atomic package exchange failed")


def manage(root, action, arg):
    require(root.is_absolute() and not root.is_symlink() and root.is_dir(), "use existing data root")
    catalog = directory(root / "engines")
    store = directory(root / "voice-history")
    with os.fdopen(os.open(store / ".lock", os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600), "r+") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if action == "install":
            source = Path(arg)
            manifest, metadata = inspect_pack(source)
            key = manifest["id"]
            require(not store.resolve().is_relative_to(source.resolve()), "source contains catalog")
        else:
            key = identifier(arg)
        live = catalog / key
        history = directory(store / key)
        require(not live.is_symlink(), "linked package")
        if live.exists():
            # A damaged payload must still be removable and recoverable.
            require(live.is_dir(), "unrelated entry")
            current = read_object(live / "manifest.json")
            require(current["id"] == key and current["capability"] == "speech"
                    and "voice.json" in current["assets"], "unrelated package")
            state = root / "engines-state.json"
            if state.exists():
                require(read_object(state).get("selected", {}).get("speech") != "pkg:" + key,
                        "switch Speech to Current setting before replacing an active pack")
        if action == "remove":
            require(live.exists(), "package is absent")
            target = history / str(time.time_ns())
            require(not os.path.lexists(target), "revision collision")
            live.rename(target)
            return target
        if action == "rollback":
            revisions = sorted((p for p in history.iterdir() if p.name.isdecimal()), key=lambda p: int(p.name))
            require(revisions, "no earlier revision")
            incoming = revisions[-1]
            manifest, metadata = inspect_pack(incoming)
            require(manifest["id"] == key, "wrong revision")
        elif action == "install":
            if live.exists():
                _, previous = inspect_pack(live)
                require(previous["model"] == metadata["model"], "use another ID for another model")
            incoming = Path(tempfile.mkdtemp(prefix=".incoming-", dir=history))
            try:
                if sys.platform == "darwin":
                    # Preserve Gatekeeper quarantine and extended attributes.
                    subprocess.run(["/bin/cp", "-pR", str(source.absolute()) + "/.", incoming], check=True)
                else:
                    shutil.copytree(source, incoming, symlinks=True, dirs_exist_ok=True)
                incoming.chmod(0o700)
                require(inspect_pack(incoming) == (manifest, metadata), "source changed during copy")
            except BaseException:
                shutil.rmtree(incoming)
                raise
        else:
            raise ValueError("unknown operation")
        if live.exists():
            if action == "install":
                revision = history / str(time.time_ns())
                require(not os.path.lexists(revision), "revision collision")
                incoming.rename(revision)
                incoming = revision
            exchange(live, incoming)
        else:
            incoming.rename(live)
        return live


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["inspect", "install", "rollback", "remove"])
    parser.add_argument("package", help="directory for inspect/install, package ID otherwise")
    parser.add_argument("--root", type=Path, help="existing Heimdall edition data directory")
    args = parser.parse_args()
    if args.action == "inspect":
        print(json.dumps(inspect_pack(Path(args.package)), indent=2))
    else:
        require(args.root, "specify --root")
        print(manage(args.root, args.action, args.package))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        sys.exit(f"Voice package rejected: {error}")
