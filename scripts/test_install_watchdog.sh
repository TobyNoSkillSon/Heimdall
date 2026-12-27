#!/bin/zsh
# Scenario tests for scripts/install_watchdog.sh. Nothing live: a fake app bundle and repo in a temp dir, and fake
# pgrep/pkill/osascript/open on PATH that only read and write a state file. The real Heimdall is never looked at.
# Each scenario runs the watchdog with a 1 s step and a few seconds of lifetime, in its own folder; they all run at
# once (25 s one after another, about 7 s together).
set -u
setopt NO_BG_NICE   # under check.sh's nice 19, zsh's default renice of background jobs fails ("nice(5) failed")
HERE=$(cd "$(dirname "$0")" && pwd)
WD="$HERE/install_watchdog.sh"
ROOT=$(mktemp -d "${TMPDIR:-/tmp}/heimdall-watchdog-test.XXXXXX")
ROOT=$(cd "$ROOT" && pwd -P)   # one spelling: the steps compare the watchdog's paths as text
trap 'rm -rf "$ROOT"' EXIT
failures=0

# Fakes: "running" is the file $ROOT/state/running. The menu Quit (osascript) and pkill remove it; open creates it.
mkdir -p "$ROOT/bin"
cat > "$ROOT/bin/pgrep" <<'EOF'
#!/bin/sh
[ -f "$FAKE_STATE/running" ] && echo 4242
EOF
cat > "$ROOT/bin/codesign" <<'EOF'
#!/bin/sh
case "$1" in -d) echo 'designated => identifier "dev.heimdall.t3app"' ;; esac
exit 0
EOF
cat > "$ROOT/bin/pkill" <<'EOF'
#!/bin/sh
rm -f "$FAKE_STATE/running"
EOF
cat > "$ROOT/bin/osascript" <<'EOF'
#!/bin/sh
cat > "$FAKE_STATE/last-script"
echo quit >> "$FAKE_STATE/menu-quits"
rm -f "$FAKE_STATE/running"
EOF
cat > "$ROOT/bin/open" <<'EOF'
#!/bin/sh
echo "$1" >> "$FAKE_STATE/opened"
touch "$FAKE_STATE/running"
EOF
chmod +x "$ROOT/bin/"*

# One scenario: fresh dirs, a "new" app installed and running, a "previous" app in dist/rollback/previous.
setup() {
  S="$ROOT/$1"
  mkdir -p "$S/repo/dist/rollback/previous" "$S/Applications/Heimdall.app" "$S/temp" "$S/state"
  echo new > "$S/Applications/Heimdall.app/build"
  echo previous > "$S/repo/dist/rollback/previous/build"
  touch "$S/state/running"
  MARK="$S/heimdall-night-restarted"; OK="$S/temp/heimdall-handshake-ok"; ROLLED="$S/temp/heimdall-rolled-back"
}
stale() { touch -t 202611120106 "$1"; }   # last night's leftover, as in the 12 Nov incident

# Runs the watchdog in the background; the caller may act on the marks, then calls finish.
start_watchdog() {
  env PATH="$ROOT/bin:$PATH" FAKE_STATE="$S/state" HEIMDALL_REPO="$S/repo" HEIMDALL_APP="$S/Applications/Heimdall.app" \
    WATCHDOG_TEMP="$S/temp" WATCHDOG_MARK="$MARK" WATCHDOG_PIDFILE="$S/pid" WATCHDOG_LIFETIME_S=${LIFE:-6} \
    WATCHDOG_HANDSHAKE_S=${HS:-2} WATCHDOG_GRACE_S=60 WATCHDOG_STEP_S=1 WATCHDOG_QUIT_WAIT_S=2 WATCHDOG_SETTLE_S=0 \
    zsh "$WD" > "$S/log" 2>&1 &
  PID=$!
}
finish() { wait $PID; CODE=$?; }

check() {  # check <description> <condition...>
  local what=$1; shift
  if "$@"; then print -r -- "ok   $NAME: $what"
  else print -r -- "FAIL $NAME: $what"; sed 's/^/     | /' "$S/log"; failures=$((failures + 1)); fi
}
not_rolled_back() { [[ ! -e $ROLLED && "$(cat "$S/Applications/Heimdall.app/build")" == new && -d "$S/repo/dist/rollback/previous" && ! -e "$S/state/menu-quits" ]]; }
rolled_back() { [[ -f $ROLLED && "$(cat "$S/Applications/Heimdall.app/build")" == previous && ! -e "$S/repo/dist/rollback/previous" && -f "$S/state/opened" ]]; }

# 1. The incident: a stale restart mark from last night, no handshake. Must never roll back.
scenario_1() {
  NAME=stale-restart-mark; setup $NAME; stale "$MARK"
  start_watchdog; finish
  check "exits at its lifetime" [ $CODE -eq 0 ]
  check "no rollback, app untouched, no menu quit" not_rolled_back
  check "logs the stale mark it ignored" grep -q "ignoring stale mark $MARK" "$S/log"
  check "never saw a restart" eval '! grep -q "restart seen" "$S/log"'
}

# 2. Stale restart mark and stale handshake (both leftovers, as at 15:47): no rollback, and the stale handshake does
#    not end the watch early either.
scenario_2() {
  NAME=stale-both; setup $NAME; stale "$MARK"; stale "$OK"
  start_watchdog; finish
  check "no rollback" not_rolled_back
  check "stale handshake did not end the watch" eval '! grep -q "handshake file present" "$S/log" && grep -q "lifetime reached" "$S/log"'
}

# 3. A stale mark that the installer then touches (the real swap): counts from the touch, and with no handshake the
#    rollback still works.
scenario_3() {
  NAME=stale-then-fresh-restart; setup $NAME; stale "$MARK"
  start_watchdog; sleep 1; touch "$MARK"; finish
  check "rolls back after the fresh restart (exit 1)" [ $CODE -eq 1 ]
  check "previous app restored and relaunched, failed build kept" eval 'rolled_back && ls -d "$S"/repo/dist/rollback/failed-* >/dev/null'
  check "quit through the menu" [ -f "$S/state/menu-quits" ]
}

# 4. A stale handshake does not cover a fresh restart that never shakes hands.
scenario_4() {
  NAME=stale-handshake-fresh-restart; setup $NAME; stale "$OK"
  start_watchdog; sleep 1; touch "$MARK"; finish
  check "rolls back" eval '[ $CODE -eq 1 ] && rolled_back'
}

# 5. The normal good install: fresh restart, then a fresh handshake.
scenario_5() {
  NAME=fresh-handshake; setup $NAME; stale "$MARK"; stale "$OK"
  LIFE=10 HS=5 start_watchdog; sleep 1; touch "$MARK"; sleep 1; touch "$OK"; finish
  check "exits OK on the fresh handshake" eval '[ $CODE -eq 0 ] && grep -q "handshake file present" "$S/log"'
  check "no rollback" not_rolled_back
}

# 6. ---- t3native ---- the t3 edition's install (parity gap 4; Heimdall.app since the rename of 4 Dec): its own app,
#    rollback folder and marks.
scenario_6() {
  NAME=heimdall-t3; S="$ROOT/$NAME"
  mkdir -p "$S/repo/dist/rollback/previous-t3" "$S/repo/dist/rollback/previous" "$S/Applications/Heimdall.app" "$S/temp" "$S/state"
  echo new > "$S/Applications/Heimdall.app/build"; echo previous > "$S/repo/dist/rollback/previous-t3/build"
  echo personal > "$S/repo/dist/rollback/previous/build"
  touch "$S/state/running"
  MARK="$S/heimdall-t3-night-restarted"; ROLLED="$S/temp/heimdall-t3-rolled-back"
  env PATH="$ROOT/bin:$PATH" FAKE_STATE="$S/state" HEIMDALL_REPO="$S/repo" HEIMDALL_APP="$S/Applications/Heimdall.app" WATCHDOG_EDITION=t3 \
    WATCHDOG_TEMP="$S/temp" WATCHDOG_MARK="$MARK" WATCHDOG_PIDFILE="$S/pid" WATCHDOG_LIFETIME_S=6 \
    WATCHDOG_HANDSHAKE_S=2 WATCHDOG_GRACE_S=60 WATCHDOG_STEP_S=1 WATCHDOG_QUIT_WAIT_S=2 WATCHDOG_SETTLE_S=0 \
    zsh "$WD" > "$S/log" 2>&1 &
  PID=$!; sleep 1; touch "$MARK"; finish
  check "rolls back the t3 edition from its own folder" eval '[ $CODE -eq 1 ] && [ "$(cat "$S/Applications/Heimdall.app/build")" = previous ] && [ ! -e "$S/repo/dist/rollback/previous-t3" ]'
  check "the personal rollback is untouched" [ "$(cat "$S/repo/dist/rollback/previous/build")" = personal ]
  check "quit through its own menu, told by its pid" grep -q 'first process whose unix id is 4242' "$S/state/last-script"
  check "never told by a name two apps share" eval '! grep -q "tell process \"" "$S/state/last-script"'
  check "its own marks" eval '[ -f "$ROLLED" ] && grep -q "previous Heimdall (t3)" "$ROLLED" && grep -q "Applications/Heimdall.app" "$S/state/opened"'
}

# 7. Review 22 Nov B5: from a worktree, with nothing passed, the stores are the main checkout's; the first log line
#    and the check mode both name every path.
scenario_7() {
  NAME=from-a-worktree; S="$ROOT/$NAME"; local main="$S/home/Workspace/Projects/Heimdall" tree="$S/home/Workspace/Projects/Heimdall-integration"
  mkdir -p "$main/scripts" "$S/state" "$S/tmp"
  cp "$WD" "$main/scripts/install_watchdog.sh"
  git -C "$main" init -q
  git -C "$main" add scripts
  git -C "$main" -c user.name=test -c user.email=test@invalid -c commit.gpgsign=false -c core.hooksPath=/dev/null commit -qm watchdog
  git -C "$main" worktree add -q "$tree" 2>/dev/null
  local real=$(cd "$main" && pwd -P)
  local want="for Heimdall (t3): app $S/home/Applications/Heimdall.app; rollback $real/dist/rollback/previous-t3"
  env -u HEIMDALL_REPO -u HEIMDALL_APP -u WATCHDOG_TEMP PATH="$ROOT/bin:$PATH" HOME="$S/home" FAKE_STATE="$S/state" WATCHDOG_EDITION=t3 WATCHDOG_CHECK=1 \
    WATCHDOG_PIDFILE="$S/pid" zsh "$tree/scripts/install_watchdog.sh" > "$S/log" 2>&1
  check "check mode names the main checkout's rollback" grep -qF "check $want" "$S/log"
  check "and the Vault's handshake" grep -qF "handshake ${real:h:h}/Assistant/Temp/heimdall-t3-handshake-ok" "$S/log"
  check "check mode arms nothing" [ ! -e "$S/pid" ]
  touch "$S/state/running"
  env -u HEIMDALL_REPO -u HEIMDALL_APP -u WATCHDOG_TEMP PATH="$ROOT/bin:$PATH" HOME="$S/home" FAKE_STATE="$S/state" WATCHDOG_EDITION=t3 \
    WATCHDOG_PIDFILE="$S/pid" WATCHDOG_MARK="$S/tmp/mark" WATCHDOG_LIFETIME_S=0 WATCHDOG_STEP_S=1 zsh "$tree/scripts/install_watchdog.sh" > "$S/log" 2>&1
  check "the first log line names them too" eval 'head -1 "$S/log" | grep -qF "$want"'
}

# ---- The t3 edition's steps as docs/personal/nightly-build.md writes them, run in fake folders (review 22 Nov B5, S7).
NEW_COMMIT=1111111111111111111111111111111111111111
OLD_COMMIT=2222222222222222222222222222222222222222
t3_app() {  # t3_app <bundle> <commit>
  mkdir -p "$1/Contents/Resources"
  printf '%s\n' "$2" > "$1/Contents/Resources/source-commit.txt"
  printf '<?xml version="1.0"?><plist version="1.0"><dict><key>HeimdallEdition</key><string>t3</string><key>CFBundleIdentifier</key><string>dev.heimdall.t3app</string><key>CFBundleName</key><string>Heimdall</string></dict></plist>' > "$1/Contents/Info.plist"
}
# The home folder the doc's literal paths name; the steps run in a fake one.
DOC_HOME=$(grep -o '/Users/[A-Za-z0-9._-]*' "$HERE/../docs/personal/nightly-build.md" 2>/dev/null | head -1)
t3_home() {  # t3_home <name>: a fake home, and the doc's blocks rewritten into it as step-1.sh ...
  S="$ROOT/$1"; U="$S/home"; MAIN="$U/Workspace/Projects/Heimdall"; INT="$MAIN-t3n-integration"; APP="$U/Applications/Heimdall.app"
  mkdir -p "$S/state" "$S/tmp" "$S/bin" "$MAIN/dist/rollback" "$INT/scripts" "$U/Workspace/Assistant/Temp"
  cp "$WD" "$INT/scripts/install_watchdog.sh"
  t3_app "$APP" $OLD_COMMIT
  t3_app "$INT/dist/t3/Heimdall.app" $NEW_COMMIT
  # bundle.sh: says how it was called and writes the worktree's commit into the bundle.
  cat > "$INT/scripts/bundle.sh" <<EOF
#!/bin/sh
echo "bundle.sh \$* jobs=\$CARGO_BUILD_JOBS" >> "$S/state/bundled"
printf '%s\n' $NEW_COMMIT > "$INT/dist/t3/Heimdall.app/Contents/Resources/source-commit.txt"
EOF
  chmod +x "$INT/scripts/bundle.sh"
  mkdir -p "$U/Library/Application Support/Heimdall Data/logs"
  touch "$S/state/running"
  # git: the worktree's HEAD is the reviewed commit, and a tag is only written down.
  cat > "$S/bin/git" <<EOF
#!/bin/sh
case "\$*" in
  *"-t3n-integration rev-parse HEAD") echo $NEW_COMMIT ;;
  *" tag "*) echo "\$*" >> "$S/state/tags" ;;
  *) exit 1 ;;
esac
EOF
  chmod +x "$S/bin/git"
  awk -v out="$S/step-" '
    /^### Heimdall \(t3 edition\)$/ { on=1; next }
    on && /^## / { exit }
    on && /^```bash$/ { n++; file=out n ".sh"; inside=1; next }
    on && /^```$/ { if (inside) close(file); inside=0; next }
    inside { print > file }' "$HERE/../docs/personal/nightly-build.md"
  local f text
  for f in "$S"/step-*.sh; do
    text=$(<"$f")
    text=${text//\/tmp\/heimdall-t3/@TMP@/heimdall-t3}
    text=${text//$DOC_HOME/$U}
    text=${text//@TMP@/$S/tmp}
    text=${text//PASTE_THE_REVIEWED_COMMIT/$NEW_COMMIT}
    text=${text//PASTE_THE_COMMIT_TO_RETURN_TO/$OLD_COMMIT}
    print -r -- "$text" > "$f"
    # Never a real path: a block that still names one is not run.
    if [[ -z $DOC_HOME ]] || grep -qF "$DOC_HOME" "$f"; then print -r -- "FAIL $NAME: $f still names the real home"; exit 1; fi
  done
}
# The blocks in the doc's order.
BUNDLE=1 STAGE=2 SWAP=3 CLICK=4 VERIFY=5 HANDSHAKE=6 UNSTAGE=7 ROLLBACK_BY_HAND=8
t3_run() {  # t3_run <block>
  # The doc's blocks run as from a fresh shell: check.sh's exported CARGO_BUILD_JOBS is not theirs.
  env -u HEIMDALL_REPO -u HEIMDALL_APP -u WATCHDOG_TEMP -u CARGO_BUILD_JOBS PATH="$S/bin:$ROOT/bin:$PATH" HOME="$U" FAKE_STATE="$S/state" \
    WATCHDOG_MARK="$S/tmp/heimdall-t3-night-restarted" WATCHDOG_PIDFILE="$S/pid" WATCHDOG_LIFETIME_S=${LIFE:-15} \
    WATCHDOG_HANDSHAKE_S=${HS:-10} WATCHDOG_GRACE_S=60 WATCHDOG_STEP_S=1 WATCHDOG_QUIT_WAIT_S=2 WATCHDOG_SETTLE_S=0 \
    zsh "$S/step-$1.sh"
}
until_true() {  # until_true <seconds> <condition>
  local end=$(( $(date +%s) + $1 ))
  until eval "$2"; do (( $(date +%s) > end )) && return 1; sleep 0.2; done
}
app_is() { [[ "$(cat "$APP/Contents/Resources/source-commit.txt" 2>/dev/null)" == $1 ]]; }
stage_is_away() { [[ ! -e "$U/Applications/.Heimdall.app.stage" ]]; }

# 8. Today's install: the integrator stages, Toby clicks Quit, the swap follows, the handshake ends the watch.
scenario_8() {
  NAME=t3-his-click; t3_home $NAME
  mkdir -p "$MAIN/dist/rollback/previous-t3"; echo older > "$MAIN/dist/rollback/previous-t3/build"
  t3_run $STAGE > "$S/log" 2>&1
  check "stages the reviewed commit" grep -q "staged $NEW_COMMIT" "$S/log"
  t3_run $SWAP >> "$S/log" 2>&1 &
  local waiter=$!
  check "waits for his click" until_true 5 'grep -q "waiting for Quit" "$S/log"'
  check "changes nothing before it" eval 'app_is $OLD_COMMIT && [ -f "$MAIN/dist/rollback/previous-t3/build" ]'
  rm -f "$S/state/running"
  wait $waiter; CODE=$?
  check "the swap succeeds" eval '[ $CODE -eq 0 ] && app_is $NEW_COMMIT && stage_is_away'
  check "one rollback: the build he had" eval '[ "$(cat "$MAIN/dist/rollback/previous-t3/Contents/Resources/source-commit.txt")" = $OLD_COMMIT ] && [ ! -e "$MAIN/dist/rollback/previous-t3/build" ]'
  check "the watchdog's first line names the t3 edition and that rollback" eval 'head -1 "$S/tmp/heimdall-t3-watchdog.log" | grep -qF "for Heimdall (t3): app $APP; rollback $MAIN/dist/rollback/previous-t3"'
  check "opened, with the restart mark" eval 'grep -q "Applications/Heimdall.app" "$S/state/opened" && [ -f "$S/tmp/heimdall-t3-night-restarted" ]'
  local t3log="$U/Library/Application Support/Heimdall Data/logs/heimdall.log"
  print -r -- "12:00 Heimdall diagnostics started 1 commit=$OLD_COMMIT" > "$t3log"
  t3_run $VERIFY > "$S/verify" 2>&1; CODE=$?
  check "verify refuses a log whose last start is another build" eval '[ $CODE -ne 0 ] && grep -q "another build" "$S/verify"'
  print -r -- "12:01 Heimdall diagnostics started 2 commit=$NEW_COMMIT
12:01 agent: Ready
12:01 capture: source added: InputDevice \"Mic\" (generation 1)" >> "$t3log"
  t3_run $VERIFY > "$S/verify" 2>&1; CODE=$?
  check "verify reads the installed app's own log" eval '[ $CODE -eq 0 ] && grep -q "agent: Ready" "$S/verify" && grep -q "InputDevice" "$S/verify" && grep -q "verifying $NEW_COMMIT" "$S/verify"'
  check "and says the 25 minutes" eval 'grep -Eq "minutes left for the handshake: 2[45]" "$S/verify"'
  t3_run $HANDSHAKE >> "$S/log" 2>&1
  check "the handshake is tagged" grep -q "installed-t3-.*$NEW_COMMIT" "$S/state/tags"
  check "and ends the watch without a rollback" until_true 8 'grep -q "exiting OK" "$S/tmp/heimdall-t3-watchdog.log"'
  check "nothing quit it" [ ! -e "$S/state/menu-quits" ]
}

# 9. No handshake after that install: the watchdog, armed as the doc arms it, puts the build he had back.
scenario_9() {
  NAME=t3-watchdog-rollback; t3_home $NAME
  t3_run $STAGE > "$S/log" 2>&1
  rm -f "$S/state/running"
  HS=2 t3_run $SWAP >> "$S/log" 2>&1
  check "installed" grep -q "installed $NEW_COMMIT" "$S/log"
  check "rolls back by itself" until_true 14 '[ -f "$U/Workspace/Assistant/Temp/heimdall-t3-rolled-back" ]'
  check "to the build he had" app_is $OLD_COMMIT
  check "quitting the new one by pid" grep -q "unix id is 4242" "$S/state/last-script"
  check "keeping the failed build" eval 'ls -d "$MAIN"/dist/rollback/failed-2* >/dev/null'
}

# 10. S7: a bundle that is not the reviewed commit is never staged, and a stage swapped since is never installed.
scenario_10() {
  NAME=t3-wrong-commit; t3_home $NAME
  t3_app "$INT/dist/t3/Heimdall.app" $OLD_COMMIT
  t3_run $STAGE > "$S/log" 2>&1; CODE=$?
  check "refuses the stale bundle" eval '[ $CODE -ne 0 ] && ! grep -q "staged" "$S/log"'
  check "stages nothing" eval 'stage_is_away && grep -q "not the reviewed commit" "$S/log"'
  t3_app "$U/Applications/.Heimdall.app.stage" $OLD_COMMIT
  t3_run $SWAP >> "$S/log" 2>&1; CODE=$?
  check "step 2 refuses it before waiting" eval '[ $CODE -ne 0 ] && ! grep -q "waiting for Quit" "$S/log" && app_is $OLD_COMMIT'
  t3_run $UNSTAGE >> "$S/log" 2>&1
  check "step 4 takes it away" eval 'stage_is_away && [ -d "$MAIN/dist/rollback/failed-stage-t3" ]'
}

# 11. The stage changes while waiting for him, and the rollback by hand.
scenario_11() {
  NAME=t3-changed-stage-and-hand-rollback; t3_home $NAME
  t3_run $STAGE > "$S/log" 2>&1
  t3_run $SWAP >> "$S/log" 2>&1 &
  local waiter=$!
  until_true 5 'grep -q "waiting for Quit" "$S/log"'
  t3_app "$U/Applications/.Heimdall.app.stage" $OLD_COMMIT
  rm -f "$S/state/running"
  wait $waiter; CODE=$?
  check "a changed stage: his app is opened again, unswapped" eval '[ $CODE -ne 0 ] && app_is $OLD_COMMIT && [ -f "$S/state/opened" ]'
  rm -rf "$APP"; t3_app "$APP" $NEW_COMMIT; t3_app "$MAIN/dist/rollback/previous-t3" $OLD_COMMIT
  rm -f "$S/state/running"
  t3_run $ROLLBACK_BY_HAND >> "$S/log" 2>&1
  check "the rollback by hand returns to that commit" eval 'app_is $OLD_COMMIT && grep -q "rolled back to $OLD_COMMIT" "$S/log"'
}

# 12. Re-review R6: a bundle left by an earlier night, the doc's own build command, then the stage.
scenario_12() {
  NAME=t3-bundle; t3_home $NAME
  t3_app "$INT/dist/t3/Heimdall.app" $OLD_COMMIT
  t3_run $BUNDLE > "$S/log" 2>&1; CODE=$?
  check "names what the build lacks" eval '[ $CODE -ne 0 ] && grep -q "models is missing" "$S/log" && [ ! -e "$S/state/bundled" ]'
  mkdir -p "$INT/models" "$INT/lab/drama3" "$INT/crates/drama-engine/target/release"
  touch "$INT/crates/drama-engine/target/release/heimdall-drama3-engine"
  t3_run $BUNDLE > "$S/log" 2>&1; CODE=$?
  check "bundles the reviewed commit" eval '[ $CODE -eq 0 ] && grep -q "bundled $NEW_COMMIT" "$S/log"'
  check "as the t3 edition, at full parallelism (no job cap)" grep -qx "bundle.sh --edition t3 jobs=" "$S/state/bundled"
  t3_run $STAGE >> "$S/log" 2>&1
  check "then the stage takes it" grep -q "staged $NEW_COMMIT" "$S/log"
}

# 13. The rename install (pub1204/rename, 4 Dec): WATCHDOG_RENAME=1 puts the build before back at Heimdall T3.app, where
#     it ran; the personal watch refuses the renamed t3 app; the t3 watch refuses a rollback that is not a t3 build.
scenario_13() {
  NAME=rename-install; S="$ROOT/$NAME"
  mkdir -p "$S/repo/dist/rollback/previous-t3" "$S/Applications/Heimdall.app/Contents" "$S/temp" "$S/state"
  echo new > "$S/Applications/Heimdall.app/build"; echo previous > "$S/repo/dist/rollback/previous-t3/build"
  plist() { printf '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>%s</string></dict></plist>' "$2" > "$1/Contents/Info.plist"; }
  plist "$S/Applications/Heimdall.app" dev.heimdall.t3app
  touch "$S/state/running"
  MARK="$S/heimdall-t3-night-restarted"; ROLLED="$S/temp/heimdall-t3-rolled-back"
  local common=(PATH="$ROOT/bin:$PATH" FAKE_STATE="$S/state" HEIMDALL_REPO="$S/repo" HEIMDALL_APP="$S/Applications/Heimdall.app"
    WATCHDOG_TEMP="$S/temp" WATCHDOG_MARK="$MARK" WATCHDOG_PIDFILE="$S/pid" WATCHDOG_LIFETIME_S=6
    WATCHDOG_HANDSHAKE_S=2 WATCHDOG_GRACE_S=60 WATCHDOG_STEP_S=1 WATCHDOG_QUIT_WAIT_S=2 WATCHDOG_SETTLE_S=0)
  env $common WATCHDOG_EDITION=personal zsh "$WD" > "$S/log" 2>&1; CODE=$?
  check "the personal watch refuses the renamed t3 app" eval '[ $CODE -eq 2 ] && grep -q "is the t3 edition" "$S/log" && [ ! -e "$S/pid" ]'
  env $common WATCHDOG_EDITION=personal WATCHDOG_RENAME=1 HEIMDALL_APP="$S/elsewhere.app" zsh "$WD" > "$S/log" 2>&1; CODE=$?
  check "WATCHDOG_RENAME is for the t3 watch only" eval '[ $CODE -eq 2 ] && grep -q "for WATCHDOG_EDITION=t3 only" "$S/log"'
  mkdir -p "$S/repo/dist/rollback/previous-t3/Contents"; plist "$S/repo/dist/rollback/previous-t3" dev.heimdall.app
  env $common WATCHDOG_EDITION=t3 WATCHDOG_RENAME=1 zsh "$WD" > "$S/log" 2>&1; CODE=$?
  check "the t3 watch refuses a personal build as its rollback" eval '[ $CODE -eq 2 ] && grep -q "is not a t3 build" "$S/log"'
  plist "$S/repo/dist/rollback/previous-t3" dev.heimdall.t3app
  env $common WATCHDOG_EDITION=t3 WATCHDOG_RENAME=1 WATCHDOG_CHECK=1 zsh "$WD" > "$S/log" 2>&1
  check "its first line says where the rollback goes" grep -qF "for Heimdall (t3): app $S/Applications/Heimdall.app; rollback $S/repo/dist/rollback/previous-t3; restart mark $MARK; handshake $S/temp/heimdall-t3-handshake-ok; rollback goes back to $S/Applications/Heimdall T3.app" "$S/log"
  env $common WATCHDOG_EDITION=t3 WATCHDOG_RENAME=1 zsh "$WD" > "$S/log" 2>&1 &
  PID=$!; sleep 1; touch "$MARK"; finish
  check "rolls back to Heimdall T3.app, where the build before ran" eval '[ $CODE -eq 1 ] && [ "$(cat "$S/Applications/Heimdall T3.app/build")" = previous ] && [ ! -e "$S/repo/dist/rollback/previous-t3" ]'
  check "the failed renamed build is kept, nothing left at Heimdall.app" eval '[ ! -e "$S/Applications/Heimdall.app" ] && ls "$S/repo/dist/rollback" | grep -q "^failed-" && [ "$(cat "$S/repo/dist/rollback"/failed-*/build)" = new ]'
  check "opens the build before and says where" eval 'grep -qx "$S/Applications/Heimdall T3.app" "$S/state/opened" && grep -q "previous Heimdall (t3) at $S/Applications/Heimdall T3.app" "$ROLLED"'
  # Something already at Heimdall T3.app: the rollback stops with the previous build kept, never overwriting.
  S2="$S/in-the-way"; mkdir -p "$S2/repo/dist/rollback/previous-t3" "$S2/Applications/Heimdall.app" "$S2/Applications/Heimdall T3.app" "$S2/temp" "$S2/state"
  echo new > "$S2/Applications/Heimdall.app/build"; echo previous > "$S2/repo/dist/rollback/previous-t3/build"; echo theirs > "$S2/Applications/Heimdall T3.app/build"
  touch "$S2/state/running"; local mark2="$S2/mark"
  env PATH="$ROOT/bin:$PATH" FAKE_STATE="$S2/state" HEIMDALL_REPO="$S2/repo" HEIMDALL_APP="$S2/Applications/Heimdall.app" WATCHDOG_EDITION=t3 WATCHDOG_RENAME=1 \
    WATCHDOG_TEMP="$S2/temp" WATCHDOG_MARK="$mark2" WATCHDOG_PIDFILE="$S2/pid" WATCHDOG_LIFETIME_S=6 \
    WATCHDOG_HANDSHAKE_S=2 WATCHDOG_GRACE_S=60 WATCHDOG_STEP_S=1 WATCHDOG_QUIT_WAIT_S=2 WATCHDOG_SETTLE_S=0 \
    zsh "$WD" > "$S/log" 2>&1 &
  PID=$!; sleep 1; touch "$mark2"; finish
  check "a bundle in the way stops it, nothing overwritten" eval '[ $CODE -eq 2 ] && [ "$(cat "$S2/Applications/Heimdall T3.app/build")" = theirs ] && [ "$(cat "$S2/repo/dist/rollback/previous-t3/build")" = previous ] && grep -q "in the way" "$S2/temp/heimdall-t3-rolled-back"'
  check "and leaves the running build as it is" eval '[ "$(cat "$S2/Applications/Heimdall.app/build")" = new ] && [ -f "$S2/state/running" ] && [ ! -e "$S2/state/menu-quits" ]'
}

# Every scenario in its own subshell at once; each exits with its failure count, printed in order afterwards.
typeset -A pids   # keyed by scenario number: the public export runs 1-7 and 13 only
SCENARIOS=({1..13})
# A public export leaves docs/personal out: the doc's steps are then not there to run.
[[ -f "$HERE/../docs/personal/nightly-build.md" ]] || SCENARIOS=({1..7} 13)
for n in $SCENARIOS; do ( scenario_$n; exit $failures ) > "$ROOT/scenario-$n.out" 2>&1 & pids[$n]="$!"; done
for n in $SCENARIOS; do
  wait ${pids[$n]}; failures=$((failures + $?))
  cat "$ROOT/scenario-$n.out"
done

if (( failures )); then print -r -- "install_watchdog: $failures check(s) failed"; exit 1; fi
print -r -- "install_watchdog: all scenarios passed"
