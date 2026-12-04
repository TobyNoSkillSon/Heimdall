#!/bin/zsh
# Install watchdog for a night-pass restart of Heimdall (docs/personal/nightly-build.md, night 1022 handshake).
# Start it detached BEFORE swapping the bundle:
#   HEIMDALL_REPO=<main checkout> nohup zsh <worktree>/scripts/install_watchdog.sh >/tmp/heimdall-watchdog.log 2>&1 &!
# The script's repo and the stores' repo are two things (review 22 Nov B5): the rollback and handshake always live
# with the main checkout (git's common folder), also when the script runs from a worktree. WATCHDOG_CHECK=1 prints the
# paths it would watch and exits: run it before any click.
# It lives at most 40 minutes. After the installer touches $MARK (the new build was launched), it waits for
# $OK (written by the restarted Heimdall's agent). No $OK within 25 minutes of the restart, or Heimdall not running
# for three checks in a row after a 90 s grace, and it quits the new build, restores dist/rollback/previous,
# relaunches it and writes $ROLLED with the reason.
# Only marks written after the watchdog started count: a $MARK or $OK older than its start is a leftover from an
# earlier install and is ignored (logged once at arming), so it can neither trigger a rollback nor end the watch early
# (incident 12 Nov 15:47: last night's /tmp/heimdall-night-restarted rolled a healthy Heimdall back at once).
# ---- t3native ---- WATCHDOG_EDITION=t3 (parity gap 4, 21 Nov) watches Heimdall T3 instead: ~/Applications/Heimdall
# T3.app (found by its executable's full path; that is also called Heimdall), its own rollback
# dist/rollback/previous-t3 and its own marks (heimdall-t3-…), so the two apps' installs never read each other's.
# ---- rename (pub1204/rename, 4 Dec) ---- Heimdall T3 is plain Heimdall now: WATCHDOG_EDITION=t3 watches
# ~/Applications/Heimdall.app (the t3 edition, app ID dev.heimdall.t3app; still its own rollback and marks). The one
# install that renames it (lab/rename-1204/runbook.md) adds WATCHDOG_RENAME=1: its rollback goes back where that build
# ran, ~/Applications/Heimdall T3.app (its Keychain rule and its own-process check name that bundle), and the data
# folder is left renamed (the build before reads it through its pointer and the link). The personal edition's watch
# refuses an app there that is the t3 edition, and the t3 watch refuses a rollback that is not a t3 build.
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
if common=$(git -C "$here" rev-parse --path-format=absolute --git-common-dir 2>/dev/null) && [[ ${common:t} == .git ]]; then here=${common:h}; fi
H=${HEIMDALL_REPO:-$here}
EDITION=${WATCHDOG_EDITION:-personal}
case "$EDITION" in
  personal) APP_NAME=Heimdall; BUNDLE_NAME=Heimdall; TAG=heimdall; ROLLBACK_DIR=previous ;;
  t3) APP_NAME="Heimdall (t3)"; BUNDLE_NAME=Heimdall; TAG=heimdall-t3; ROLLBACK_DIR=previous-t3 ;;
  *) print -r -- "watchdog: WATCHDOG_EDITION is personal or t3, not $EDITION" >&2; exit 2 ;;
esac
APP=${HEIMDALL_APP:-$HOME/Applications/$BUNDLE_NAME.app}
ROLLBACK="$H/dist/rollback/$ROLLBACK_DIR"
# Where the rollback goes back to: the app's own place, or (the rename install) where the build before ran.
RESTORE_TO=$APP
if [[ -n ${WATCHDOG_RENAME:-} ]]; then
  [[ $EDITION == t3 ]] || { print -r -- "watchdog: WATCHDOG_RENAME is for WATCHDOG_EDITION=t3 only" >&2; exit 2; }
  RESTORE_TO=${WATCHDOG_RESTORE_TO:-${APP:h}/Heimdall T3.app}
fi
# The app ID in a bundle's Info.plist, or nothing when it cannot be read (the tests' fake bundles have none).
bundle_id() { plutil -extract CFBundleIdentifier raw "$1/Contents/Info.plist" 2>/dev/null; }
if [[ $EDITION == personal && "$(bundle_id "$APP")" == dev.heimdall.t3app ]]; then
  print -r -- "watchdog: $APP is the t3 edition (renamed 4 Dec): watch it with WATCHDOG_EDITION=t3; nothing armed" >&2; exit 2
fi
if [[ $EDITION == t3 && -d "$ROLLBACK" && -n "$(bundle_id "$ROLLBACK")" && "$(bundle_id "$ROLLBACK")" != dev.heimdall.t3app ]]; then
  print -r -- "watchdog: $ROLLBACK is not a t3 build ($(bundle_id "$ROLLBACK")); nothing armed" >&2; exit 2
fi
# The agent writes the handshake into its home's Assistant/Temp, two levels above the checkout (Projects/Heimdall).
TEMP=${WATCHDOG_TEMP:-$(cd "$H/../.." && pwd)/Assistant/Temp}
OK="$TEMP/$TAG-handshake-ok"
ROLLED="$TEMP/$TAG-rolled-back"
MARK=${WATCHDOG_MARK:-/tmp/$TAG-night-restarted}
LIFETIME=${WATCHDOG_LIFETIME_S:-2400}     # 40 min hard lifetime
HANDSHAKE=${WATCHDOG_HANDSHAKE_S:-1500}   # 25 min after the restart
GRACE=${WATCHDOG_GRACE_S:-90}
STEP=${WATCHDOG_STEP_S:-10}
PROC=${WATCHDOG_PROC:-Heimdall}          # tests use a stand-in process name
QUIT_WAIT=${WATCHDOG_QUIT_WAIT_S:-60}

log() { print -r -- "$(date '+%H:%M:%S') watchdog: $*"; }
PATHS="for $APP_NAME: app $APP; rollback $ROLLBACK; restart mark $MARK; handshake $OK"
[[ $RESTORE_TO == "$APP" ]] || PATHS="$PATHS; rollback goes back to $RESTORE_TO"
if [[ -n ${WATCHDOG_CHECK:-} ]]; then log "check $PATHS"; exit 0; fi
start=$(date +%s)
echo $$ > ${WATCHDOG_PIDFILE:-/tmp/$TAG-watchdog.pid}
log "started (pid $$) $PATHS; lifetime ${LIFETIME}s, handshake ${HANDSHAKE}s"

# A mark counts only if it was written at or after this watchdog's start.
fresh() { [[ -f "$1" ]] && (( $(stat -f %m "$1") >= start )); }
for f in "$MARK" "$OK"; do
  [[ -f "$f" ]] && ! fresh "$f" && log "ignoring stale mark $f (written $(date -r $(stat -f %m "$f") '+%F %T'), before this watchdog started)"
done

# The main app only: a running Heimdall also has `Heimdall --heimdall-guardian-root …` children that outlive it.
running() {  # running [bundle]: the app (default) or another bundle's main process
  if [[ $PROC == Heimdall ]]; then pgrep -fx "${1:-$APP}/Contents/MacOS/Heimdall" >/dev/null 2>&1
  else pgrep -x "$PROC" >/dev/null 2>&1; fi
}

quit_heimdall() {
  running || return 0
  # Told by pid, never by name: to System Events both apps are named Heimdall, and `process "Heimdall"` finds
  # Heimdall T3 as well (read live, 22 Nov).
  local pid=
  [[ $PROC == Heimdall ]] && pid=$(pgrep -fx "$APP/Contents/MacOS/Heimdall" | head -1)
  [[ -n $pid ]] && osascript <<EOF >/dev/null 2>&1
tell application "System Events" to tell (first process whose unix id is $pid)
  repeat with b in menu bars
    try
      click menu bar item 1 of b
      delay 0.4
      click (first menu item of menu 1 of menu bar item 1 of b whose name begins with "Quit ")
      exit repeat
    end try
  end repeat
end tell
EOF
  [[ $PROC == Heimdall ]] || pkill -TERM -x "$PROC"
  for i in $(seq 1 $QUIT_WAIT); do running || return 0; sleep 1; done
  # Last resort only: the build being rolled back is unresponsive to its own Quit.
  log "orderly quit failed after 60 s; sending SIGTERM"
  if [[ $PROC == Heimdall ]]; then pkill -TERM -fx "$APP/Contents/MacOS/Heimdall"; else pkill -TERM -x "$PROC"; fi
  for i in $(seq 1 30); do running || return 0; sleep 1; done
  return 1
}

rollback() {
  local reason=$1
  log "ROLLING BACK: $reason"
  if [[ ! -d "$ROLLBACK" ]]; then
    log "no rollback at $ROLLBACK; leaving the current app"
    print -r -- "$(date '+%F %T') rollback impossible (no $ROLLBACK): $reason" > "$ROLLED"
    exit 2
  fi
  # The rename install's place for the build before must be free; checked before anything is quit or moved, so a
  # blocked rollback leaves the running build as it is.
  if [[ $RESTORE_TO != "$APP" && ( -e "$RESTORE_TO" || -L "$RESTORE_TO" ) ]]; then
    log "$RESTORE_TO is in the way; nothing quit or moved; the previous build stays at $ROLLBACK"
    print -r -- "$(date '+%F %T') rollback stopped ($RESTORE_TO in the way): $reason. Nothing quit or moved; previous build at $ROLLBACK." > "$ROLLED"
    exit 2
  fi
  quit_heimdall || log "Heimdall still running after quit attempts"
  local failed="$H/dist/rollback/failed-$(date +%Y%m%dT%H%M%S)"
  [[ -d "$APP" ]] && mv "$APP" "$failed"
  mv "$ROLLBACK" "$RESTORE_TO"
  ${WATCHDOG_OPEN:-open} "$RESTORE_TO"
  sleep ${WATCHDOG_SETTLE_S:-20}
  local up=no; running "$RESTORE_TO" && up=yes
  print -r -- "$(date '+%F %T') rolled back to the previous $APP_NAME at $RESTORE_TO: $reason. Previous app relaunched: $up. Failed build kept at $failed." > "$ROLLED"
  log "rolled back; relaunched=$up"
  exit 1
}

restarted=0; down=0
while true; do
  now=$(date +%s)
  (( now - start > LIFETIME )) && { log "lifetime reached; exiting"; exit 0; }
  fresh "$OK" && { log "handshake file present; exiting OK"; exit 0; }
  if (( restarted == 0 )) && fresh "$MARK"; then restarted=$(stat -f %m "$MARK"); log "restart seen at $restarted"; fi
  if (( restarted > 0 )); then
    (( now - restarted > HANDSHAKE )) && rollback "no handshake within $((HANDSHAKE / 60)) minutes of the restart"
    if (( now - restarted > GRACE )); then
      if running; then down=0; else down=$((down + 1)); log "Heimdall not running ($down)"; fi
      (( down >= 3 )) && rollback "Heimdall was not running after the restart"
    fi
  elif (( now - start > 600 )); then
    # Installer never marked a restart within 10 minutes: make sure something is running.
    running || rollback "no restart mark after 10 minutes and Heimdall not running"
  fi
  sleep $STEP
done
