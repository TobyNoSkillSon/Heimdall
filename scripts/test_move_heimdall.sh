#!/bin/bash
# Scenario tests for scripts/move_heimdall.sh with a local target folder (no ssh, no app): a lab source folder with
# databases, links, a nested folder with spaces and SQLite's -shm and -wal files, copied into lab target folders in a
# temp dir. The bundle id names no app, so nothing real is looked at or quit.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
MOVE="$HERE/move_heimdall.sh"
ROOT=$(mktemp -d "${TMPDIR:-/tmp}/heimdall-move-test.XXXXXX")
ROOT=$(cd "$ROOT" && pwd -P)
trap 'rm -rf "$ROOT"' EXIT
export HEIMDALL_T3_BUNDLE_ID=test.invalid.heimdall-move TMPDIR="$ROOT/tmp"
mkdir -p "$TMPDIR"
failures=0 passed=0

check() {  # check <name> <condition...>
  local name=$1; shift
  if "$@"; then passed=$((passed + 1)); else failures=$((failures + 1)); echo "FAIL: $name" >&2; fi
}

make_source() {  # a lab Heimdall (t3 edition) folder
  local s=$1
  mkdir -p "$s/archive/packs" "$s/agent" "$s/floating-islands/islands" "$s/logs" "$s/models/drama 3 weights" "$s/journal"
  echo '{"theme":"dark"}' > "$s/settings.json"
  echo '{"data":"/Users/old/x","home":"/Users/old","user_home":"/Users/old"}' > "$s/folder.json"
  printf 'line %s\n' 1 2 3 > "$s/journal/2026-11-20.jsonl"
  echo '{"id":"a"}' > "$s/floating-islands/islands/a.json"
  head -c 300000 /dev/urandom > "$s/models/drama 3 weights/weights.bin"
  echo log > "$s/logs/heimdall.log"
  ln -s "drama 3 weights" "$s/models/drama3"
  ln -s /nowhere/outside "$s/models/elsewhere"
  sqlite3 "$s/agent/crew.sqlite" 'create table t(x); insert into t values (1), (2);'
  sqlite3 "$s/archive/packs/hot.sqlite" '.filectrl persist_wal 1' 'PRAGMA journal_mode=WAL;' 'create table t(x);' \
    'insert into t values (1);' >/dev/null
  sqlite3 "$s/workers.db" 'create table w(x);'
  echo 'not a database' > "$s/notes.db"
  touch -t 202611201000 "$s/settings.json"
}
snapshot() { ( cd "$1" && find . -print0 | LC_ALL=C sort -z | xargs -0 stat -f '%N %m %z %p' && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 shasum -a 256 ); }
same_tree() { diff -r --no-dereference -x '*-shm' "$1" "$2" >/dev/null; }

# 1. A move into an empty place: everything arrives, verifies, and the source is not touched.
S1="$ROOT/s1/Heimdall T3" T1="$ROOT/t1/Heimdall T3"
make_source "$S1"
before=$(snapshot "$S1")
out=$("$MOVE" --source "$S1" "$T1" 2>&1); rc=$?
check "move exits 0 ($out)" [ "$rc" = 0 ]
check "the copy equals the source" same_tree "$S1" "$T1"
check "no -shm travels" bash -c "! grep -q -- -shm '$T1.heimdall-move/manifest.sha256'"
check "the -wal travels" grep -q 'hot.sqlite-wal' "$T1.heimdall-move/manifest.sha256"
check "the source is untouched" [ "$before" = "$(snapshot "$S1")" ]
check "three databases checked" grep -q '3 databases pass integrity_check' <<<"$out"
check "links kept as links" [ "$(readlink "$T1/models/drama3")" = "drama 3 weights" ]
check "the outside link is named" grep -q 'elsewhere -> /nowhere/outside' <<<"$out"
check "the manifest is kept beside the folder" [ -s "$T1.heimdall-move/manifest.sha256" ]
check "the copy is marked verified" [ "$(cat "$T1.heimdall-move/state")" = verified ]
check "the steps left are printed" grep -q 'home pointer' <<<"$out"
check "the work folder is removed" [ -z "$(ls -A "$TMPDIR")" ]

# 2. A second run onto the verified copy refuses (not newer, not empty) and changes nothing.
after1=$(snapshot "$T1")
out=$("$MOVE" --source "$S1" "$T1" 2>&1); rc=$?
check "an existing target refuses ($out)" [ "$rc" = 2 ]
check "it names --over-older" grep -q -- '--over-older' <<<"$out"
check "the target is unchanged" [ "$after1" = "$(snapshot "$T1")" ]

# 3. A target with newer files refuses, even with --over-older.
T3="$ROOT/t3/folder"; mkdir -p "$T3"; echo newer > "$T3/settings.json"; touch -t 203001010000 "$T3/settings.json"
out=$("$MOVE" --source "$S1" --over-older "$T3" 2>&1); rc=$?
check "a newer target refuses ($out)" [ "$rc" = 2 ]
check "it says newer" grep -q 'newer' <<<"$out"
check "the newer folder is kept as it was" [ "$(cat "$T3/settings.json")" = newer ] && [ ! -e "$T3/journal" ]

# 4. An older target with --over-older is renamed aside, never deleted.
T4="$ROOT/t4/folder"; mkdir -p "$T4"; echo old > "$T4/old.txt"; touch -t 202001010000 "$T4/old.txt"
out=$("$MOVE" --source "$S1" --over-older "$T4" 2>&1); rc=$?
check "an older target with --over-older moves ($out)" [ "$rc" = 0 ]
check "the copy equals the source" same_tree "$S1" "$T4"
aside=$(ls -d "$T4".before-move-* 2>/dev/null | head -1)
check "the older folder is kept aside" [ -n "$aside" ] && [ "$(cat "$aside/old.txt")" = old ]

# 5. A corrupted database fails the integrity check (exit 3), though every hash matches.
S5="$ROOT/s5/folder" T5="$ROOT/t5/folder"
make_source "$S5"
sqlite3 "$S5/agent/big.sqlite" 'create table t(x); with recursive c(i) as (select 1 union all select i + 1 from c where i < 4000) insert into t select randomblob(200) from c;'
printf 'garbage%.0s' $(seq 1 600) | dd of="$S5/agent/big.sqlite" bs=1 seek=5000 conv=notrunc 2>/dev/null
out=$("$MOVE" --source "$S5" "$T5" 2>&1); rc=$?
check "a corrupt database fails verification ($out)" [ "$rc" = 3 ]
check "it names the database" grep -q 'FAIL database ./agent/big.sqlite' <<<"$out"
check "the failed copy stays marked as copying" [ "$(cat "$T5.heimdall-move/state")" = copying ]

# 6. A copy damaged in transit fails the hash check; the next run continues it and verifies.
S6="$ROOT/s6/folder" T6="$ROOT/t6/folder"
make_source "$S6"
mkdir -p "$ROOT/fakebin"
cat > "$ROOT/fakebin/rsync" <<'EOF'
#!/bin/bash
# The real rsync, then one byte of the journal changes on the target (the last argument).
/usr/bin/rsync "$@" || exit $?
for last; do :; done
printf X | dd of="${last%/}/journal/2026-11-20.jsonl" bs=1 seek=0 conv=notrunc 2>/dev/null
EOF
chmod +x "$ROOT/fakebin/rsync"
out=$(PATH="$ROOT/fakebin:$PATH" "$MOVE" --source "$S6" "$T6" 2>&1); rc=$?
check "a damaged copy fails verification ($out)" [ "$rc" = 3 ]
check "it names the hashes" grep -q 'FAIL hashes' <<<"$out"
out=$("$MOVE" --source "$S6" "$T6" 2>&1); rc=$?
check "the next run continues the copy ($out)" [ "$rc" = 0 ] && grep -q 'unfinished copy' <<<"$out"
check "and the copy equals the source" same_tree "$S6" "$T6"

# 7. A file held open in the folder (Heimdall still running) refuses before anything is written.
T7="$ROOT/t7/folder"
exec 3<"$S1/settings.json"
out=$("$MOVE" --source "$S1" "$T7" 2>&1); rc=$?
exec 3<&-
check "an open file refuses ($out)" [ "$rc" = 2 ]
check "it names the process" grep -q "^$$ " <<<"$out"
check "nothing was created on the target" [ ! -e "$T7" ] && [ ! -e "$T7.heimdall-move" ]

# 8. A dry run checks and copies nothing; a target inside the source refuses.
T8="$ROOT/t8/folder"
out=$("$MOVE" --source "$S1" --dry-run "$T8" 2>&1); rc=$?
check "a dry run passes ($out)" [ "$rc" = 0 ] && [ ! -e "$T8" ]
out=$("$MOVE" --source "$S1" "$S1/inside" 2>&1); rc=$?
check "a target inside the source refuses" [ "$rc" = 2 ] && [ ! -e "$S1/inside" ]
check "the source is still untouched" [ "$before" = "$(snapshot "$S1")" ]

# 9. The ssh route, through a fake ssh that runs each command in a lab "remote home" as a login shell would: the default
# place (the same path under the target's home), a path with spaces, the manifest sent over the same shell.
mkdir -p "$ROOT/sshbin" "$ROOT/remote-home" "$ROOT/home/Library/Application Support"
cat > "$ROOT/sshbin/ssh" <<'EOF'
#!/bin/bash
# ssh [-o opt]... host command...: the command runs in $FAKE_REMOTE_HOME through sh, as sshd would run it.
while [[ "$1" == -o ]]; do shift 2; done
shift
PATH="${FAKE_REMOTE_PATH:-$PATH}"
cd "$FAKE_REMOTE_HOME" && exec /bin/sh -c "$*"
EOF
chmod +x "$ROOT/sshbin/ssh"
S9="$ROOT/home/Library/Application Support/Heimdall T3"
make_source "$S9"
out=$(HOME="$ROOT/home" FAKE_REMOTE_HOME="$ROOT/remote-home" PATH="$ROOT/sshbin:$PATH" "$MOVE" --source "$S9" user@newmac 2>&1); rc=$?
T9="$ROOT/remote-home/Library/Application Support/Heimdall T3"
check "the ssh route moves ($out)" [ "$rc" = 0 ]
check "to the same place under the target's home" same_tree "$S9" "$T9"
check "the manifest arrived beside it" [ "$(cat "$T9.heimdall-move/state")" = verified ]
check "the steps left name the target" grep -q 'user@newmac:Library/Application Support/Heimdall T3' <<<"$out"

# 10. A refused dry run creates nothing, not even inside the source.
out=$("$MOVE" --source "$S1" --dry-run "$S1/newdir/copy" 2>&1); rc=$?
check "a dry run into the source refuses" [ "$rc" = 2 ]
check "and leaves no folder in the source" [ ! -e "$S1/newdir" ]

# 11. An unfinished copy that was used since (a newer file on the target) refuses instead of continuing.
S11="$ROOT/s11/folder" T11="$ROOT/t11/folder"
make_source "$S11"
out=$(PATH="$ROOT/fakebin:$PATH" "$MOVE" --source "$S11" "$T11" 2>&1)
echo used > "$T11/new-on-target.txt"; touch -t 203001010000 "$T11/new-on-target.txt"
out=$("$MOVE" --source "$S11" "$T11" 2>&1); rc=$?
check "a used unfinished copy refuses ($out)" [ "$rc" = 2 ]
check "and its new file is kept" [ "$(cat "$T11/new-on-target.txt")" = used ]

# 12. rsync 3 here, openrsync on the target: no rsync-3-only options; a path with spaces refuses before the target
# changes. The shim says "version 3", logs its arguments and runs openrsync without the rsync 3 options.
mkdir -p "$ROOT/rsync3"
cat > "$ROOT/rsync3/rsync" <<'EOF'
#!/bin/bash
if [[ "$1" == --version ]]; then echo "rsync  version 3.4.1  protocol version 32"; exit 0; fi
echo "$*" >> "$RSYNC_LOG"
args=(); for a; do case "$a" in -AX|-s|--info=progress2) ;; *) args+=("$a") ;; esac; done
exec /usr/bin/rsync "${args[@]}"
EOF
chmod +x "$ROOT/rsync3/rsync"
export RSYNC_LOG="$ROOT/rsync.log"
mkdir -p "$ROOT/remote-home2"
S12="$ROOT/home/plainfolder"; make_source "$S12"
out=$(HOME="$ROOT/home" FAKE_REMOTE_HOME="$ROOT/remote-home2" FAKE_REMOTE_PATH="/usr/bin:/bin" PATH="$ROOT/rsync3:$ROOT/sshbin:$PATH" "$MOVE" --source "$S12" --to "moved/plain/" user@newmac 2>&1); rc=$?
check "rsync 3 to openrsync moves ($out)" [ "$rc" = 0 ]
check "without -AX" bash -c "! grep -q -- -AX '$RSYNC_LOG'"
check "a trailing slash in --to keeps the manifest beside the folder" [ "$(cat "$ROOT/remote-home2/moved/plain.heimdall-move/state")" = verified ]
check "and the copy equals the source" same_tree "$S12" "$ROOT/remote-home2/moved/plain"
out=$(HOME="$ROOT/home" FAKE_REMOTE_HOME="$ROOT/remote-home2" FAKE_REMOTE_PATH="/usr/bin:/bin" PATH="$ROOT/rsync3:$ROOT/sshbin:$PATH" "$MOVE" --source "$S12" --to "with space/x" user@newmac 2>&1); rc=$?
check "spaces with openrsync on the target refuse ($out)" [ "$rc" = 2 ]
check "before anything is made there" [ ! -e "$ROOT/remote-home2/with space" ]

# ---- review round 1 (20 Nov): each scenario names the defect it pins ----

# 13. The default identity is the edition's (Sol B1, Opus B2): dev.heimdall.t3app; without a pointer, its fresh folder.
check "the help names dev.heimdall.t3app" bash -c "'$MOVE' --help | grep -q dev.heimdall.t3app"
H13="$ROOT/home13"; S13="$H13/Library/Application Support/Heimdall T3"; make_source "$S13"
out=$(env -u HEIMDALL_T3_BUNDLE_ID HOME="$H13" "$MOVE" --dry-run "$ROOT/t13/x" 2>&1); rc=$?
check "no pointer: the fresh folder is the source ($out)" [ "$rc" = 0 ] && grep -q "from $S13 to" <<<"$out"
mkdir -p "$H13/Library/Application Support/dev.heimdall.t3app" "$ROOT/elsewhere13"; make_source "$ROOT/elsewhere13/f"
printf '{"home": "%s", "data": "%s"}\n' "$H13" "$ROOT/elsewhere13/f" > "$H13/Library/Application Support/dev.heimdall.t3app/home.json"
out=$(env -u HEIMDALL_T3_BUNDLE_ID HOME="$H13" "$MOVE" --dry-run "$ROOT/t13/x" 2>&1); rc=$?
check "the dev.heimdall.t3app pointer names the source ($out)" [ "$rc" = 0 ] && grep -q "from $ROOT/elsewhere13/f to" <<<"$out"

# 14. A dry run and a refused run leave Heimdall T3 running (Sol should-fix 7, Neon should-fix 10, Opus should-fix 4).
mkdir -p "$ROOT/appbin"
sleep 300 & APP=$!
printf '#!/bin/bash\nkill -0 %s 2>/dev/null && echo %s\n' "$APP" "'\"pid\"=$APP'" > "$ROOT/appbin/lsappinfo"
printf '#!/bin/bash\necho "$*" >> "$OSA_LOG"\n' > "$ROOT/appbin/osascript"
chmod +x "$ROOT/appbin/lsappinfo" "$ROOT/appbin/osascript"
export OSA_LOG="$ROOT/osa.log"; : > "$OSA_LOG"
check "the fake app is seen" grep -q "\"pid\"=$APP" <<<"$(PATH="$ROOT/appbin:$PATH" lsappinfo)"
out=$(PATH="$ROOT/appbin:$PATH" "$MOVE" --source "$S1" --dry-run "$ROOT/t14/x" 2>&1); rc=$?
check "a dry run with the app running passes ($out)" [ "$rc" = 0 ] && grep -q 'a real run quits it' <<<"$out"
out=$(PATH="$ROOT/appbin:$PATH" "$MOVE" --source "$S1" --over-older "$T3" 2>&1); rc=$?
check "a refused run refuses ($out)" [ "$rc" = 2 ]
check "neither quit the app" [ ! -s "$OSA_LOG" ] && kill -0 "$APP" 2>/dev/null
kill "$APP" 2>/dev/null; wait "$APP" 2>/dev/null

# 15. A database whose -wal holds frames not yet in it: the check on the target only reads, so the copy keeps the
# manifest's bytes and times, and a failed copy can be continued (Neon B1, Opus should-fix 3, Sol should-fix 3).
S15="$ROOT/s15/folder" T15="$ROOT/t15/folder"; make_source "$S15"
( cd "$S15/agent" && python3 -I -c '
import sqlite3, os
c = sqlite3.connect("live.sqlite"); c.execute("pragma journal_mode=wal"); c.execute("pragma wal_autocheckpoint=0")
c.execute("create table t(x)"); c.executemany("insert into t values (?)", [(i,) for i in range(500)]); c.commit()
os._exit(0)' )
rm -f "$S15/agent/live.sqlite-shm"
find "$S15" -exec touch -h -t 202601010000 {} +
check "the source -wal has frames" [ -s "$S15/agent/live.sqlite-wal" ]
out=$(PATH="$ROOT/fakebin:$PATH" "$MOVE" --source "$S15" "$T15" 2>&1); rc=$?
check "the damaged copy fails ($out)" [ "$rc" = 3 ]
check "the target's database keeps its time" [ "$(stat -f %m "$T15/agent/live.sqlite")" = "$(stat -f %m "$S15/agent/live.sqlite")" ]
out=$("$MOVE" --source "$S15" "$T15" 2>&1); rc=$?
check "the copy is continued and verifies ($out)" [ "$rc" = 0 ] && grep -q 'unfinished copy' <<<"$out"
check "the target's database and -wal are the source's bytes" cmp -s "$S15/agent/live.sqlite" "$T15/agent/live.sqlite"
check "the -wal too" cmp -s "$S15/agent/live.sqlite-wal" "$T15/agent/live.sqlite-wal"
check "and both match the kept manifest" bash -c "cd '$T15' && shasum -a 256 -c --quiet '$T15.heimdall-move/manifest.sha256'"

# 16. A .sqlite file whose header is damaged fails; it is not skipped (Sol should-fix 3, Neon should-fix 8).
S16="$ROOT/s16/folder" T16="$ROOT/t16/folder"; make_source "$S16"
printf 'XXXXXXXXXXXXXXXX' | dd of="$S16/agent/crew.sqlite" bs=1 seek=0 conv=notrunc 2>/dev/null
out=$("$MOVE" --source "$S16" "$T16" 2>&1); rc=$?
check "a damaged header fails ($out)" [ "$rc" = 3 ] && grep -q 'FAIL database ./agent/crew.sqlite' <<<"$out"

# 17. Short-lived secrets and queued Setup commands stay behind (Sol should-fix 4).
S17="$ROOT/s17/folder" T17="$ROOT/t17/folder"; make_source "$S17"
mkdir -p "$S17/secrets" "$S17/setup/requests"; echo key > "$S17/secrets/secret-1.txt"; echo '{}' > "$S17/setup/requests/r.json"
echo '{}' > "$S17/setup/status.json"
out=$("$MOVE" --source "$S17" "$T17" 2>&1); rc=$?
check "the move passes ($out)" [ "$rc" = 0 ]
check "no secret travels" [ ! -e "$T17/secrets/secret-1.txt" ] && ! grep -q secret-1 "$T17.heimdall-move/manifest.sha256"
check "no queued command travels, Setup's status does" [ ! -e "$T17/setup/requests/r.json" ] && [ -f "$T17/setup/status.json" ]

# 18. Weights the folder only links to travel inside it (Sol should-fix 5); --weights-link keeps the link.
S18="$ROOT/s18/folder" T18="$ROOT/t18/folder" W18="$ROOT/cache18/drama-3"; make_source "$S18"
mkdir -p "$W18/sub"; head -c 200000 /dev/urandom > "$W18/sub/model.safetensors"; echo '{}' > "$W18/config.json"
rm "$S18/models/drama3"; ln -s "$W18" "$S18/models/drama3"
out=$("$MOVE" --source "$S18" "$T18" 2>&1); rc=$?
check "a move with outside weights passes ($out)" [ "$rc" = 0 ]
check "the weights arrive as models/drama3 itself" [ -d "$T18/models/drama3" ] && [ ! -L "$T18/models/drama3" ] && cmp -s "$W18/sub/model.safetensors" "$T18/models/drama3/sub/model.safetensors"
check "the weights are in the manifest" grep -q './models/drama3/sub/model.safetensors' "$T18.heimdall-move/manifest.sha256"
check "the source still links" [ "$(readlink "$S18/models/drama3")" = "$W18" ]
out=$("$MOVE" --source "$S18" --weights-link "$ROOT/t18b/folder" 2>&1); rc=$?
check "--weights-link keeps the link ($out)" [ "$rc" = 0 ] && [ "$(readlink "$ROOT/t18b/folder/models/drama3")" = "$W18" ]

# 19. An unfinished copy of another folder is never continued over (Sol B2).
S19="$ROOT/s19/folder" T19="$ROOT/t19/folder"; make_source "$S19"; make_source "$ROOT/s19b/folder"
out=$(PATH="$ROOT/fakebin:$PATH" "$MOVE" --source "$S19" "$T19" 2>&1)
find "$ROOT/s19b/folder" -exec touch -h -t 202901010000 {} +
out=$("$MOVE" --source "$ROOT/s19b/folder" "$T19" 2>&1); rc=$?
check "another folder's unfinished copy refuses ($out)" [ "$rc" = 2 ] && grep -q 'unfinished copy of another folder' <<<"$out"

# 20. Bad targets and a folder never opened by the app refuse before anything happens (Neon should-fix 9, Neon B4).
out=$("$MOVE" --source "$S1" / 2>&1); rc=$?
check "/ refuses ($out)" [ "$rc" = 2 ]
out=$(HOME="$ROOT/home" "$MOVE" --source "$S1" --over-older "$ROOT/home" 2>&1); rc=$?
check "the home refuses ($out)" [ "$rc" = 2 ] && [ -d "$ROOT/home" ] && [ -z "$(ls -d "$ROOT"/home.before-move-* 2>/dev/null)" ]
out=$("$MOVE" --source "$S1" --to "~" user@newmac 2>&1); rc=$?
check "--to ~ refuses ($out)" [ "$rc" = 2 ]
S20="$ROOT/s20/folder"; make_source "$S20"; rm "$S20/folder.json"
out=$("$MOVE" --source "$S20" "$ROOT/t20/folder" 2>&1); rc=$?
check "no folder.json refuses ($out)" [ "$rc" = 2 ] && grep -q 'folder.json' <<<"$out" && [ ! -e "$ROOT/t20" ]

# 21. Integration review 21 Nov (F27): a move already holding the target refuses and writes nothing; a finished run
# leaves no lock; a link inside the folders that never travel (secrets) does not fail the check.
S21="$ROOT/s21/folder" T21="$ROOT/t21/folder"; make_source "$S21"
mkdir -p "$T21.heimdall-move.lock"
out=$("$MOVE" --source "$S21" "$T21" 2>&1); rc=$?
check "a held target lock refuses ($out)" [ "$rc" = 2 ] && grep -q 'another move' <<<"$out" && [ ! -e "$T21" ] && [ -d "$T21.heimdall-move.lock" ]
rmdir "$T21.heimdall-move.lock"
mkdir -p "$S21/secrets"; ln -s /nowhere/key "$S21/secrets/key-link"
out=$("$MOVE" --source "$S21" "$T21" 2>&1); rc=$?
check "a link in secrets/ does not fail the check ($out)" [ "$rc" = 0 ] && [ ! -e "$T21/secrets/key-link" ]
check "the lock is gone after the run" [ ! -e "$T21.heimdall-move.lock" ]

# 22. The rename of 4 Dec: with no pointer and no --source, the fresh folder is Heimdall Data (Heimdall T3 a link to it),
# and a home not renamed yet still moves its real Heimdall T3 folder; never the link itself.
H22="$ROOT/home22"; SUP22="$H22/Library/Application Support"; make_source "$SUP22/Heimdall Data"; ln -s "$SUP22/Heimdall Data" "$SUP22/Heimdall T3"
out=$(HOME="$H22" "$MOVE" --dry-run "$ROOT/t22/copy" 2>&1); rc=$?
moved_from() { [ "$rc" = 0 ] && grep -qF "$1" <<<"$out" && { [ -z "${2:-}" ] || ! grep -qF "$2" <<<"$out"; }; }
check "a renamed home moves Heimdall Data ($out)" moved_from "Support/Heimdall Data" "Support/Heimdall T3"
H22b="$ROOT/home22b"; make_source "$H22b/Library/Application Support/Heimdall T3"
out=$(HOME="$H22b" "$MOVE" --dry-run "$ROOT/t22b/copy" 2>&1); rc=$?
check "a home not renamed yet moves Heimdall T3 ($out)" moved_from "Support/Heimdall T3"

echo "move_heimdall: $passed passed, $failures failed"
exit $(( failures > 0 ))
