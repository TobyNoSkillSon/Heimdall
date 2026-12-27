#!/bin/bash
# Moves Heimdall's one folder to another Mac over SSH (docs/t3native/one-folder.md). An agent runs it end to end:
#
#   scripts/move_heimdall.sh [options] <ssh-target | /local/folder>
#
#   <ssh-target>        user@host (or a Host from ~/.ssh/config): the folder goes to the same place under the target's
#                       home as under this Mac's home (another user name is fine), or to --to
#   /local/folder       a path on this Mac: the folder is copied there (tests, a disk mounted from the new Mac)
#   --source DIR        the folder to move (default: Heimdall's home pointer, else its fresh folder
#                       ~/Library/Application Support/Heimdall Data, or Heimdall T3 before the rename of 4 Dec)
#   --to PATH           the folder's path on the ssh target (relative paths are under the target's home)
#   --over-older        an older, non-empty folder on the target is renamed aside to <folder>.before-move-<time>
#   --app-id ID         Heimdall T3's bundle id (default $HEIMDALL_T3_BUNDLE_ID, else dev.heimdall.t3app)
#   --weights-link      keep models/drama3 a link to weights outside the folder instead of carrying them in it
#   --dry-run           every check on both Macs and the plan; leaves Heimdall T3 running, hashes and copies nothing
#
# Steps: check the target (no newer folder, enough free space, its tools) before anything else; quit Heimdall T3
# cleanly and check nothing has a file open in the folder; write a sha256 manifest of every file (and a list of every
# link) outside the folder; rsync over SSH; on the target check every hash, the file and link counts and a read-only
# SQLite `PRAGMA integrity_check` on every database; then print the steps left. The source folder is only ever read:
# nothing is written, checkpointed or removed in it. Short-lived secrets (secrets/) and queued Setup commands
# (setup/requests/) stay behind. Drama 3 weights that models/drama3 links to outside the folder travel inside it.
#
# Exit codes: 0 moved and verified (or --dry-run passed); 2 refused (target newer or not empty, app still running,
# not enough space, bad arguments); 3 the copy failed verification; 1 anything else.
set -euo pipefail

APP_ID="${HEIMDALL_T3_BUNDLE_ID:-dev.heimdall.t3app}"   # crates/home T3_ID, scripts/bundle.sh ("Heimdall.app")
APP_DATA="Library/Application Support/Heimdall Data"     # crates/home T3_DATA: the fresh folder, before a home is picked
APP_DATA_BEFORE="Library/Application Support/Heimdall T3" # its name before the rename of 4 Dec (crates/home rename.rs)
SOURCE="" TARGET="" TO="" OVER_OLDER=0 DRY=0 WEIGHTS_LINK=0
QUIT_WAIT="${MOVE_HEIMDALL_QUIT_WAIT:-60}"

say() { printf '%s\n' "$*"; }
refuse() { printf 'refused: %s\n' "$*" >&2; exit 2; }
die() { printf 'failed: %s\n' "$*" >&2; exit 1; }

while (( $# )); do
  case "$1" in
    --source) SOURCE="${2:?--source needs a folder}"; shift 2 ;;
    --to) TO="${2:?--to needs a path}"; shift 2 ;;
    --over-older) OVER_OLDER=1; shift ;;
    --app-id) APP_ID="${2:?--app-id needs an id}"; shift 2 ;;
    --weights-link) WEIGHTS_LINK=1; shift ;;
    --dry-run) DRY=1; shift ;;
    -h|--help) sed -n '2,28p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    -*) refuse "unknown option $1" ;;
    *) [[ -z "$TARGET" ]] || refuse "one target only"; TARGET="$1"; shift ;;
  esac
done
[[ -n "$TARGET" ]] || refuse "name the target: user@host or a local folder (see --help)"

# ---- the source folder -------------------------------------------------------------------------------------------
# Heimdall T3's pointer (crates/home): {"home": ..., "data": ...}; data defaults to <home>/.heimdall-t3 (crates/home T3_DIR). Without a pointer
# (no home picked yet), its fresh folder.
if [[ -z "$SOURCE" ]]; then
  pointer="$HOME/Library/Application Support/$APP_ID/home.json"
  if [[ -f "$pointer" ]]; then
    SOURCE="$(plutil -extract data raw -o - "$pointer" 2>/dev/null || true)"
    if [[ -z "$SOURCE" ]]; then
      home="$(plutil -extract home raw -o - "$pointer" 2>/dev/null)" || refuse "$pointer names no home"
      SOURCE="$home/.heimdall-t3"
    fi
  elif [[ -d "$HOME/$APP_DATA_BEFORE" && ! -L "$HOME/$APP_DATA_BEFORE" ]]; then SOURCE="$HOME/$APP_DATA_BEFORE"   # not renamed yet
  elif [[ -d "$HOME/$APP_DATA" ]]; then SOURCE="$HOME/$APP_DATA"
  else refuse "no --source, no home pointer at $pointer and no $HOME/$APP_DATA"
  fi
fi
[[ -d "$SOURCE" ]] || refuse "$SOURCE is not a folder"
SOURCE="$(cd "$SOURCE" && pwd -P)"
[[ "$SOURCE" != / ]] || refuse "the source can't be /"
[[ -n "$(ls -A "$SOURCE")" ]] || refuse "$SOURCE is empty: nothing to move"
# Where the folder was last opened (crates/home/src/relocate.rs): without it the new Mac can't tell which paths to
# rewrite.
[[ -f "$SOURCE/folder.json" ]] || refuse "$SOURCE has no folder.json: start Heimdall T3 once on this Mac (it records where the folder is, so the new Mac can rewrite its paths), quit it, and run again"
HOME_P="$(cd "$HOME" && pwd -P)"

# ---- the target --------------------------------------------------------------------------------------------------
REMOTE=""
if [[ "$TARGET" == /* || "$TARGET" == ./* || "$TARGET" == ../* ]]; then
  [[ -z "$TO" ]] || refuse "--to is for an ssh target; a local target is the folder itself"
  # The full path without creating anything: the nearest folder that exists, resolved, plus the rest.
  [[ ! "$TARGET" =~ ^/+$ ]] || refuse "the target can't be /"
  rest="" DST="${TARGET%/}"
  while [[ ! -d "$DST" ]]; do rest="/$(basename "$DST")$rest"; DST="$(dirname "$DST")"; done
  DST="$(cd "$DST" && pwd -P)$rest"
  DST="${DST%/}"
  # Never a whole disk, /Users or a home: --over-older would rename it aside.
  if [[ -z "$DST" || "$DST" =~ ^/[^/]*$ || "$DST" =~ ^/Volumes/[^/]+$ ]]; then refuse "name a folder for the copy, not $TARGET"; fi
  case "$HOME_P/" in "$DST"/*) refuse "name a folder for the copy, not $TARGET (it holds your home)" ;; esac
  case "$DST/" in "$SOURCE"/*) refuse "the target is inside the source folder" ;; esac
  case "$SOURCE/" in "$DST"/*) refuse "the source is inside the target folder" ;; esac
else
  REMOTE="$TARGET"
  if [[ -n "$TO" ]]; then
    TO="${TO#\~/}"; while [[ "$TO" == */ ]]; do TO="${TO%/}"; done
    if [[ -z "$TO" || "$TO" == "~" || "$TO" == "." || "$TO" =~ ^/[^/]*$ || "$TO" =~ ^/Volumes/[^/]+$ || "$TO" =~ ^/Users/[^/]+$ ]]; then
      refuse "--to names a folder for the copy, not a disk or a home"
    fi
    DST="$TO"
  else
    case "$SOURCE/" in
      "$HOME_P"/*) DST="${SOURCE#"$HOME_P"/}" ;;   # relative: under the target's home
      *) DST="$SOURCE" ;;
    esac
  fi
fi
MARK="$DST.heimdall-move"   # beside the folder on the target: the manifest and the copy's state
LOCKD="$DST.heimdall-move.lock"   # held on the target while this run changes it (integration review 21 Nov, F27)

q() { printf '%q' "$1"; }
# Runs a bash snippet on the target, locally or over ssh. Remote relative paths are under the remote home.
on_target() {
  if [[ -n "$REMOTE" ]]; then ssh -o BatchMode=yes "$REMOTE" "bash -c $(q "$1")"
  else bash -c "$1"; fi
}

# What the copy set is: every file but SQLite's shared-memory index and sockets (rebuilt, never copied), short-lived
# secrets and queued Setup commands (they belong to this Mac's run). Shared by the manifest, rsync and the target.
SELECT=( \( -path ./secrets -o -path ./setup/requests \) -prune -o -type f ! -name '*-shm' ! -name '*.sock' -print0 )
SELECT_SH="\\( -path ./secrets -o -path ./setup/requests \\) -prune -o -type f ! -name '*-shm' ! -name '*.sock'"   # then an action
RSYNC_EXCLUDES=(--exclude='*-shm' --exclude='*.sock' --exclude=/secrets/ --exclude=/setup/requests/)
# Drama 3 weights the folder only links to (crates/app/src/t3native_folder.rs): they travel as models/drama3 itself.
WEIGHTS=""
if (( ! WEIGHTS_LINK )) && [[ -L "$SOURCE/models/drama3" && -d "$SOURCE/models/drama3" ]]; then
  w="$(cd "$SOURCE/models/drama3" && pwd -P)"
  case "$w/" in "$SOURCE"/*) ;; *) WEIGHTS="$w" ;; esac
fi
sizes() {   # "newest-mtime bytes" of the copy set, weights included
  { ( cd "$SOURCE" && find . "${SELECT[@]}" | xargs -0 stat -f '%m %z' )
    [[ -z "$WEIGHTS" ]] || ( cd "$WEIGHTS" && find -L . -type f -print0 | xargs -0 stat -L -f '%m %z' ); } \
    | awk '$1 > n {n = $1} {s += $2} END {printf "%d %d", n, s}'
}
read -r NEWEST BYTES <<<"$(sizes)"

# ---- 1. the target: never newer, never a stranger's folder, enough space, its tools ------------------------------
# Checked before Heimdall T3 is quit, so a refusal or a dry run leaves it running.
SRC_ID="$(hostname -s 2>/dev/null || hostname):$SOURCE"
probe="$(on_target "
  dst=$(q "$DST") mark=$(q "$MARK")
  if [ -d \"\$dst\" ] && [ -n \"\$(ls -A \"\$dst\")\" ]; then
    newest=\$(cd \"\$dst\" && find . $SELECT_SH -print0 | xargs -0 stat -f %m | sort -n | tail -1)
    state=\$(cat \"\$mark/state\" 2>/dev/null || echo none)
    echo \"present \${newest:-0} \$state\"
    # Changed since the last run on this copy stopped (it touches checked when it ends): used since.
    if [ -f \"\$mark/checked\" ] && [ -n \"\$(cd \"\$dst\" && find . $SELECT_SH -newer \"\$mark/checked\" -print | head -c 1)\" ]; then echo used yes; fi
  else echo absent; fi
  parent=\$(dirname \"\$dst\"); while [ ! -d \"\$parent\" ]; do parent=\$(dirname \"\$parent\"); done
  echo free \$(df -k \"\$parent\" | awk 'NR == 2 {print \$4}')
  command -v sqlite3 >/dev/null && echo sqlite3 yes || echo sqlite3 no
  echo \"src=\$(cat \"\$mark/source\" 2>/dev/null)\"
  if [ -f \"\$mark/checked\" ]; then echo checked; fi
")" || die "could not reach the target $TARGET"
read -r kind tnewest tstate <<<"$(sed -n 1p <<<"$probe")"
free_kb=$(awk '/^free/ {print $2}' <<<"$probe")
tsource="$(sed -n 's/^src=//p' <<<"$probe")"
grep -q '^sqlite3 yes' <<<"$probe" || die "the target has no sqlite3 for the integrity check"
RESUME=0 ASIDE=""
if [[ "$kind" == present ]]; then
  # An unfinished copy of this folder is continued (rsync --delete --checksum runs on it), unless a file in it changed
  # after the last run on it stopped: something used it since. Files the failed run itself left newer (a damaged or
  # half-sent file) are what continuing repairs. Without that mark, newer files refuse, as for any folder.
  if [[ "$tstate" == copying && -n "$tsource" ]] && grep -q '^used yes' <<<"$probe"; then
    refuse "the target's $DST is an unfinished copy that was changed after the last run stopped; nothing was copied"
  elif [[ "$tstate" == copying && "$tsource" == "$SRC_ID" ]] && { (( tnewest <= NEWEST )) || grep -q '^checked' <<<"$probe"; }; then
    RESUME=1; say "the target holds an unfinished copy from an earlier run: continuing it"
  elif [[ "$tstate" == copying && -n "$tsource" && "$tsource" != "$SRC_ID" ]]; then
    refuse "the target's $DST is an unfinished copy of another folder ($tsource); move it aside or remove it, then run again"
  elif (( tnewest > NEWEST )); then
    refuse "the target's $DST has files newer than this Mac's folder ($(date -r "$tnewest" '+%F %T') vs $(date -r "$NEWEST" '+%F %T')); nothing was copied"
  elif [[ "$tstate" == copying ]]; then
    refuse "the target's $DST is an unfinished copy from an older version of this script; move it aside or remove it, then run again"
  elif (( OVER_OLDER )); then
    ASIDE="$DST.before-move-$(date +%Y%m%d-%H%M%S)"; say "the target's older folder will be renamed to $ASIDE"
  else
    refuse "the target already has a folder at $DST (not newer); run again with --over-older to rename it aside"
  fi
fi
need_kb=$(( BYTES / 1024 + 1048576 ))   # the folder plus 1 GB
(( RESUME )) || (( free_kb >= need_kb )) \
  || refuse "the target has $(( free_kb / 1048576 )) GB free; the folder needs $(( need_kb / 1048576 )) GB"

# The rsync on each side, chosen before anything changes on the target.
RSYNC=(rsync -aH --delete "${RSYNC_EXCLUDES[@]}")
local3=0; remote3=0; rpath="" rdst="$DST"
rsync --version 2>/dev/null | grep 'version 3' >/dev/null && local3=1
if [[ -n "$REMOTE" ]]; then
  rpath="$(ssh -o BatchMode=yes "$REMOTE" 'test -x /opt/homebrew/bin/rsync && echo /opt/homebrew/bin/rsync || command -v rsync')" \
    || die "the target has no rsync"
  ssh -o BatchMode=yes "$REMOTE" "$(q "$rpath") --version" 2>/dev/null | grep 'version 3' >/dev/null && remote3=1
else remote3=$local3; fi
# Extended attributes, ACLs and progress need rsync 3 on both sides; macOS's openrsync copies the rest.
if (( local3 && remote3 )); then RSYNC+=(-AX --info=progress2); fi
if [[ -n "$REMOTE" && ! "$DST" =~ ^[A-Za-z0-9._/+-]+$ ]]; then
  # A path with spaces: rsync 3 sends it whole (-s) to an rsync 3 on the target; openrsync passes it through the
  # remote shell, so it is quoted for that shell.
  if (( local3 )); then
    (( remote3 )) || refuse "the target path has spaces and the target's rsync is not rsync 3: run 'brew install rsync' there, or use --to without spaces"
    RSYNC+=(-s)
  else rdst="$(q "$DST")"; fi
fi
# Continuing a copy that failed its check: compare contents, not size and time (a damaged file can keep both).
if (( RESUME )); then RSYNC+=(--checksum); fi

# ---- 2. quit Heimdall T3 and check nothing holds the folder ------------------------------------------------------
app_pid() { lsappinfo info -only pid -app "bundleid=$APP_ID" 2>/dev/null | sed -n 's/.*"pid"=\([0-9][0-9]*\).*/\1/p'; }
holders() {   # "pid command" of every process with a file open under the folder
  { lsof -w -F pcn +D "$SOURCE" 2>/dev/null || true; } | awk -v root="$SOURCE/" '
    /^p/ { pid = substr($0, 2) } /^c/ { cmd = substr($0, 2) }
    /^n/ { n = substr($0, 2); if ((index(n, root) == 1 || n "/" == root) && !(pid in seen)) { seen[pid] = 1; print pid " " cmd } }'
}
pid="$(app_pid)"
if (( DRY )); then
  say "dry run: would copy about $BYTES bytes from $SOURCE to ${REMOTE:+$REMOTE:}$DST${WEIGHTS:+, with the Drama 3 weights from $WEIGHTS}"
  [[ -z "$pid" ]] || say "Heimdall T3 is running (pid $pid); a real run quits it first"
  exit 0
fi
if [[ -n "$pid" ]]; then
  say "quitting Heimdall T3 ($APP_ID, pid $pid)"
  osascript -e "tell application id \"$APP_ID\" to quit" >/dev/null 2>&1 || kill -TERM "$pid" 2>/dev/null || true
  for (( i = 0; i < QUIT_WAIT; i++ )); do [[ -z "$(app_pid)" ]] && break; sleep 1; done
  if [[ -n "$(app_pid)" ]]; then kill -TERM "$pid" 2>/dev/null || true; sleep 5; fi
  [[ -z "$(app_pid)" ]] || refuse "Heimdall T3 (pid $pid) did not quit; quit it and run again"
fi
busy="$(holders)"
[[ -z "$busy" ]] || refuse "these processes still have files open in $SOURCE; quit them and run again:
$busy"

# ---- 3. the manifest, written outside the folder -----------------------------------------------------------------
WORK="$(mktemp -d "${TMPDIR:-/tmp}/heimdall-move-$(date +%Y%m%d-%H%M%S).XXXXXX")"
case "$WORK/" in "$SOURCE"/*) die "the work folder $WORK is inside the source" ;; esac
trap 'rm -rf "$WORK"' EXIT
say "writing the manifest of $SOURCE${WEIGHTS:+ and the Drama 3 weights in $WEIGHTS}"
{ ( cd "$SOURCE" && find . "${SELECT[@]}" | LC_ALL=C sort -z | xargs -0 shasum -a 256 )
  [[ -z "$WEIGHTS" ]] || ( cd "$WEIGHTS" && find -L . -type f -print0 | LC_ALL=C sort -z | xargs -0 shasum -a 256 ) \
    | sed 's#^\([0-9a-f]*\)  \./#\1  ./models/drama3/#'
} > "$WORK/manifest.sha256"
( cd "$SOURCE" && find . \( -path ./secrets -o -path ./setup/requests \) -prune -o -type l -print0 | LC_ALL=C sort -z | while IFS= read -r -d '' l; do
    [[ -n "$WEIGHTS" && "$l" == ./models/drama3 ]] || printf '%s -> %s\n' "$l" "$(readlink "$l")"; done ) > "$WORK/links.txt"
FILES=$(wc -l < "$WORK/manifest.sha256" | tr -d ' ')
LINKS=$(wc -l < "$WORK/links.txt" | tr -d ' ')
read -r NEWEST BYTES <<<"$(sizes)"
printf '%s %s %s\n' "$FILES" "$LINKS" "$BYTES" > "$WORK/counts"
say "manifest: $FILES files, $LINKS links, $BYTES bytes"
# Links that leave the folder (a pointer to models kept elsewhere) travel as links: their targets must exist there too.
outside="$(awk -F' -> ' '$2 ~ /^\// || $2 ~ /(^|\/)\.\.(\/|$)/ {print}' "$WORK/links.txt")"

# ---- 4. copy -----------------------------------------------------------------------------------------------------
# The target is locked for this run, then checked again under the lock (integration review 21 Nov, F27): another move
# into the same place, a Heimdall T3 started on it, or any change since step 1 refuses before anything is written.
on_target "mkdir -p \"\$(dirname $(q "$LOCKD"))\" && mkdir $(q "$LOCKD")" 2>/dev/null \
  || refuse "another move into the target's $DST is running (or one was killed: remove $LOCKD there), nothing was copied"
trap 'on_target "rm -rf $(q "$LOCKD")" >/dev/null 2>&1 || true; rm -rf "$WORK"' EXIT
recheck="$(on_target "
  dst=$(q "$DST")
  if [ -d \"\$dst\" ] && [ -n \"\$(ls -A \"\$dst\")\" ]; then
    echo \"newest \$(cd \"\$dst\" && find . $SELECT_SH -print0 | xargs -0 stat -f %m | sort -n | tail -1)\"
    lsof -w -F p +D \"\$dst\" 2>/dev/null | head -1 | sed 's/^p/held /'
  else echo absent; fi
")" || die "could not reach the target $TARGET"
if grep -q '^held ' <<<"$recheck"; then refuse "a process on the target has files open in $DST (pid $(sed -n 's/^held //p' <<<"$recheck")); quit it and run again"; fi
if [[ "$kind" == absent ]] && ! grep -q '^absent' <<<"$recheck"; then refuse "the target's $DST appeared after the first check; nothing was copied"; fi
if [[ "$kind" == present ]] && [[ "$(sed -n 's/^newest //p' <<<"$recheck")" != "${tnewest:-}" ]]; then
  refuse "the target's $DST changed after the first check; nothing was copied"
fi
on_target "
  dst=$(q "$DST") mark=$(q "$MARK") aside=$(q "$ASIDE")
  set -e
  if [ -n \"\$aside\" ]; then mv \"\$dst\" \"\$aside\"; rm -rf \"\$mark\"; fi
  mkdir -p \"\$dst/models\" \"\$mark\"
  echo copying > \"\$mark/state\"
  printf '%s\\n' $(q "$SRC_ID") > \"\$mark/source\"
"
# A copy that stops part way marks when it stopped, so the next run can tell its leftovers from later use.
stopped() { on_target "touch $(q "$MARK")/checked" || true; die "the copy stopped part way; the source folder is untouched. Run again to continue it."; }
to() { if [[ -n "$REMOTE" ]]; then printf '%s' "$REMOTE:$rdst$1"; else printf '%s' "$DST$1"; fi; }
RSH=(); [[ -z "$REMOTE" ]] || RSH=(-e 'ssh -o BatchMode=yes' --rsync-path="$rpath")
if [[ -n "$WEIGHTS" ]]; then
  "${RSYNC[@]}" ${RSH[@]+"${RSH[@]}"} --exclude=/models/drama3 "$SOURCE/" "$(to /)" || stopped
  say "copying the Drama 3 weights from $WEIGHTS into models/drama3"
  "${RSYNC[@]}" -L ${RSH[@]+"${RSH[@]}"} "$WEIGHTS/" "$(to /models/drama3/)" || stopped
else
  "${RSYNC[@]}" ${RSH[@]+"${RSH[@]}"} "$SOURCE/" "$(to /)" || stopped
fi
# The manifest goes beside the folder on the target (through the same shell as every other target command).
tar -C "$WORK" -cf - manifest.sha256 links.txt counts | on_target "tar -C $(q "$MARK") -xf -"

# ---- 5. verify on the target -------------------------------------------------------------------------------------
say "verifying on the target"
verdict="$(on_target "
  dst=$(q "$DST") mark=$(q "$MARK")
  mark=\"\$(cd \"\$(dirname \"\$mark\")\" && pwd)/\$(basename \"\$mark\")\"   # absolute before cd
  cd \"\$dst\" || { echo 'FAIL no folder'; exit 0; }
  read files links bytes < \"\$mark/counts\"
  shasum -a 256 -c --quiet \"\$mark/manifest.sha256\" > \"\$mark/shasum.out\" 2>&1 \\
    || echo \"FAIL hashes: \$(head -20 \"\$mark/shasum.out\")\"
  got=\$(find . $SELECT_SH -print0 | tr -cd '\\0' | wc -c | tr -d ' ')
  [ \"\$got\" = \"\$files\" ] || echo \"FAIL files: \$got on the target, \$files in the manifest\"
  find . \\( -path ./secrets -o -path ./setup/requests \\) -prune -o -type l -print0 | LC_ALL=C sort -z | while IFS= read -r -d '' l; do printf '%s -> %s\n' \"\$l\" \"\$(readlink \"\$l\")\"; done > \"\$mark/links.target\"
  cmp -s \"\$mark/links.txt\" \"\$mark/links.target\" || echo \"FAIL links differ\"
  # Every database, read-only: a read-write open would fold a copied -wal into the copy, changing the bytes just
  # verified and their time. A .db file may be something else (SQLite's header says); .sqlite and .sqlite3 must be
  # databases, or empty.
  find . -type f \\( -name '*.sqlite' -o -name '*.sqlite3' -o -name '*.db' \\) -print0 | while IFS= read -r -d '' db; do
    case \"\$db\" in *.db) [ \"\$(head -c 15 \"\$db\")\" = 'SQLite format 3' ] || continue ;; esac
    [ -s \"\$db\" ] || { echo \"DB ok \$db\"; continue; }
    r=\$(sqlite3 -readonly \"\$db\" 'PRAGMA integrity_check' 2>&1 | head -5)
    if [ \"\$r\" = ok ]; then echo \"DB ok \$db\"; else echo \"FAIL database \$db: \$r\"; fi
  done
  touch \"\$mark/checked\"
")" || die "verification could not run on the target"
dbs=$(grep -c '^DB ok' <<<"$verdict" || true)
if grep -q '^FAIL' <<<"$verdict"; then
  printf '%s\n' "$verdict" | grep '^FAIL' >&2
  say "the copy at ${REMOTE:+$REMOTE:}$DST did NOT verify; the source folder is untouched. Run again to continue the copy." >&2
  exit 3
fi
on_target "echo verified > $(q "$MARK")/state"
say "verified: $FILES files and $LINKS links match the manifest; $dbs databases pass integrity_check"
[[ -z "$outside" ]] || say "links that point outside the folder (their targets must exist on the new Mac too):
$outside"

# ---- 6. what is left ---------------------------------------------------------------------------------------------
where="${REMOTE:+$REMOTE:}$DST"
cat <<EOF

The folder is at $where. The source folder on this Mac is untouched; keep it until step 5 passes.
Left to do on the new Mac (docs/install-by-agent.md):
  1. Install Heimdall T3 and T3 Code (the guide's "Install" step).
  2. Write Heimdall T3's home pointer:
       ~/Library/Application Support/$APP_ID/home.json = {"home": "<home folder>", "data": "<the folder's full path>"}
  3. Launch Heimdall T3 once: it rewrites the folder's own paths for the new Mac (folder.json). The moved settings
     mark Setup finished, so at start it writes its missing MCP entry for Claude Code and the relay's harness (other
     harnesses: Setup's Connect T3 Code step or the guide's "harness apply"), and while no other Heimdall runs it
     points the deny-list hook at itself (the hook found before is kept in harness-backups/hook-before-t3.json).
     The phone's pairing lives in ~/Library/Application Support/HeimdallRemote, which this move does not carry:
     the phone pairs again on the new Mac.
  4. The user grants Microphone, Screen Recording, System Audio Recording and Accessibility, signs in to their agent
     accounts in T3 Code and re-enters any API keys (the Keychain does not travel).
  5. Run the guide's checks (docs/install-by-agent.md, "Check every part") until every one passes.
EOF
