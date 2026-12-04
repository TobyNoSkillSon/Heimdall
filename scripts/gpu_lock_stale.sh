#!/bin/bash
# gpu_lock_stale.sh <lock>: removes the shared GPU lock when its holder is gone, and exits 0; exits 1 if it is held or absent.
# Two holders write it: check.sh writes a file "check.sh pid N (...)"; a training bench's gpu_lock.py makes a directory
# with owner.json {"pid": N}. Same rule as gpu_lock.py: stale only when that pid is dead, or when a directory has had no
# owner.json for over a minute. A live holder's lock is never removed, however old.
lock="$1" pid=""
if [[ -d "$lock" ]]; then
  pid=$(python3 -c 'import json,sys; print(int(json.load(open(sys.argv[1]))["pid"]))' "$lock/owner.json" 2>/dev/null)
  if [[ -z "$pid" ]]; then
    (( $(date +%s) - $(stat -f %m "$lock" 2>/dev/null || date +%s) > 60 )) || exit 1
  fi
elif [[ -f "$lock" ]]; then
  pid=$(sed -nE 's/.* pid ([0-9]+).*/\1/p' "$lock" | head -1)
  [[ -n "$pid" ]] || exit 1   # a holder we can't read: wait for it rather than guess
else
  exit 1
fi
if [[ -n "$pid" ]] && { kill -0 "$pid" 2>/dev/null || [[ "$(kill -0 "$pid" 2>&1)" == *"not permitted"* ]]; }; then exit 1; fi
echo "GPU lock $lock was left by pid ${pid:-?}, which is gone: $(cat "$lock" "$lock/owner.json" 2>/dev/null | tr '\n' ' ')" >&2
rm -rf "$lock"
