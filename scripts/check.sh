#!/bin/bash
# Heimdall's one check. Never installs, never launches the installed app, never requests permissions.
#
#   scripts/check.sh --change [BASE]   check my change: the tests of every crate the change can reach (scripts/
#                                      affected_crates.py; BASE defaults to main), their doctests, the script tests
#   scripts/check.sh --tests           every workspace test, doctest and gate; works on an uncommitted tree
#   scripts/check.sh                   ready to install on Toby's Mac (the short one): every test above, except the
#                                      public edition's gates unless public code changed since his last install (tag
#                                      installed-t3-*), the signed personal candidate in the fast build profile and its
#                                      verify, then the model tests one at a time under the GPU lock
#                                      (scripts/model_tests.py); sources must be committed (scripts/bundle.sh)
#   scripts/check.sh --release         the public release (the long one): everything above with the public edition's
#                                      gates always, and the candidate in the full release profile (LTO, one codegen unit)
#   scripts/check.sh --models          only the model tests, as the full check runs them (after a full check that could not
#                                      take the GPU lock)
#   scripts/check.sh --status          the run in progress in this worktree, or the last one's result
#
# One run per worktree at a time: a second one stops at once and names the running one and its log (no waiting).
# Each run writes its own folder, target/check/<time>-<mode>/ (target/check/latest points at the newest), with one log
# per step, `times`, `failed`, each nextest run's JUnit report (<step>.junit.xml, every test's time) and `result`;
# nothing is overwritten or truncated.
#
# Every step runs at normal priority with every core, and the public edition's build and the doctests run beside the
# suite (Toby, 4 Dec 11:42: no nice and no job caps unless he asks). HEIMDALL_JOBS overrides.
#
# Tests run under cargo-nextest (all test binaries at once, one process per test) with TMPDIR on a private RAM disk:
# the archive journal commits with F_FULLFSYNC, which costs milliseconds per commit on the SSD and, with every test
# process flushing at once, turned 1-5 s tests into 50-120 s ones and timeouts (1 Nov). Tests, code under test and
# its SQLite durability settings are unchanged. The candidate build and its verify run beside the tests in their own
# target directory. Both target directories persist between runs: they are the build cache.
set -euo pipefail
cd "$(dirname "$0")/.."
SELF="$PWD/scripts/check.sh"
export PATH="$HOME/.cargo/bin:$PATH" CC=/usr/bin/clang CXX=/usr/bin/clang++
# The selected Xcode (xcode-select), never the Command Line Tools by default: the speakers compiler lock
# (crates/speakers/native/build-lock.json) names Xcode's clang, and xcrun metal is Xcode's (2 Nov).
MODE="${1:-full}" BASE="${2:-main}"
case "$MODE" in full|--release|--tests|--change|--models|--status) ;; *) echo 'Usage: scripts/check.sh [--release | --change [BASE] | --tests | --models | --status]' >&2; exit 2 ;; esac
LOCK="${HEIMDALL_CHECK_LOCK:-$(git rev-parse --absolute-git-dir)/heimdall-check.lock}"   # override: tests only

if [[ "$MODE" == --status ]]; then
  if [[ -f "$LOCK.info" ]] && ! lockf -k -s -t 0 "$LOCK" true 2>/dev/null; then echo "running: $(cat "$LOCK.info")"; exit 0; fi
  if [[ -e target/check/latest ]]; then echo "last: $(cat target/check/latest/result 2>/dev/null || echo 'no result (stopped early)') ($(readlink target/check/latest))"; else echo 'no run yet'; fi
  exit 0
fi
# Take this worktree's lock (released by the kernel when the run ends, however it ends).
if [[ -z "${HEIMDALL_CHECK_LOCKED:-}" ]]; then
  set +e
  lockf -k -s -t 0 "$LOCK" env HEIMDALL_CHECK_LOCKED=1 "$SELF" "$@"
  status=$?
  if (( status == 75 )); then
    echo "Another check is running in this worktree: $(cat "$LOCK.info" 2>/dev/null). Wait for it to finish; its result (scripts/check.sh --status) names its mode and commit, and only a full run on the commit you install clears an install." >&2
  fi
  exit $status
fi
# A suite launches AppKit test executables even for offscreen assertions.
# Fail the gate instead of skipping tests or interrupting a fullscreen game.
check_game_session() {
  local names
  names="$(/bin/ps -axo comm=)" || { echo "Cannot check for an active game." >&2; return 1; }
  if printf '%s\n' "$names" | tr '\\' '/' | grep -Eiv '[.]log[[:space:]]*$' | grep -Ei '(/steamapps/common/.+|(^|/)(Democracy ?4([.]exe)?|Sikarugir|wine(64)?(-preloader)?))[[:space:]]*$' >/dev/null; then
    echo "Game active. Defer the full check and all UI tests." >&2
    return 1
  fi
}
check_game_session || exit 1
command -v cargo-nextest >/dev/null || { echo 'cargo-nextest is missing (docs/contributing.md).' >&2; exit 1; }

STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
RUN="$PWD/target/check/$STAMP-${MODE#--}"
# Toby, 4 Dec 19:53: "short ones for just fixing bugs and checking whether it works, and for the public release we only
# have the long one." --release is the full run with the release profile and every edition; from here on it runs as full.
RELEASE=0; if [[ "$MODE" == --release ]]; then RELEASE=1 MODE=full; fi
mkdir -p "$RUN"; : >"$RUN/failed"
ln -sfn "$RUN" target/check/latest
echo "pid $$, ${MODE#--} since $(date '+%H:%M:%S'), log $RUN" > "$LOCK.info"
trap 'rm -f "$LOCK.info"' EXIT
COMMIT="$(git rev-parse HEAD)" DIRTY=""
[[ -z "$(git status --porcelain --untracked-files=no)" ]] || DIRTY=" with uncommitted changes"
# Keep the ten newest run folders (logs and the verify replay's lab data).
ls -1d "$PWD"/target/check/*/ | grep -v '/latest/$' | sort -r | tail -n +11 | while read -r old; do rm -rf "$old"; done
TEST_TARGET="${TEST_TARGET:-${CARGO_TARGET_DIR:-$PWD/target/test}}"
CANDIDATE_TARGET="${CARGO_TARGET_DIR:-$PWD/target/release-candidate}"
unset CARGO_TARGET_DIR
# Incremental caches pile up, one per feature set (the workspace, the public edition, each --change subset): drop the
# ones no build has touched for a week (13 Nov: 44 GB of incremental caches in main's test target, 12 GB of them older
# than 7 days). A dropped set's next build compiles its own crates afresh, once.
if [[ -d "$TEST_TARGET/debug/incremental" ]]; then
  find "$TEST_TARGET/debug/incremental" -mindepth 1 -maxdepth 1 -type d -mtime +7 -exec rm -rf {} +
fi
# Object files left in deps/ by test builds with line tables (before 14 Nov; the test profile has no debug info now):
# 217,564 in main's on 13 Nov, and CoreText lists that folder in every test that first draws text (1.5 s per test
# process at that size, 0.1 s at 24,000 files, measured). Nothing reads them any more.
if [[ -d "$TEST_TARGET/debug/deps" ]]; then find "$TEST_TARGET/debug/deps" -maxdepth 1 -name '*.o' -delete; fi
# A worktree's first run starts from a copy-on-write clone of main's worktree test target (no disk until files change): the third-party crates and MLX's CMake build are reused, only Heimdall's own crates rebuild (cold
# 746 s -> 454 s at two jobs, 1 Nov). Cargo relocates the cloned build-script outputs to the new folder. Heimdall's
# own crates always rebuild: their fingerprints are removed, because their test binaries carry absolute paths into
# the target they were built in (CARGO_BIN_EXE_*) and cargo would not notice the folder moved; their build-script
# folders go too (their CMake caches name the old folder).
if [[ ! -e "$TEST_TARGET" ]]; then
  SEED="$(git worktree list --porcelain | awk '/^worktree /{w=$2} /^branch refs\/heads\/main$/ && !n {print w; n=1}')/target/test"
  if [[ -d "$SEED/debug" && "$SEED" != "$TEST_TARGET" ]]; then
    # Not the object files in deps/ (they belong to Heimdall's own test binaries, which rebuild here anyway) and not the
    # incremental caches (rustc cannot reuse them from another checkout's source paths: no faster rebuild, measured
    # 13 Nov). Together they were 342,000 of the 350,000 files to clone, and the clone took 13 minutes.
    seeded=1
    mkdir -p "$TEST_TARGET/debug/deps"
    while IFS= read -r -d '' entry; do
      case "$entry" in "$SEED/debug"|"$SEED/debug/deps"|"$SEED/debug/incremental") continue ;; esac
      cp -c -R "$entry" "$TEST_TARGET/${entry#"$SEED"/}" || seeded=0
    done < <(find "$SEED" "$SEED/debug" -mindepth 1 -maxdepth 1 -print0)
    find "$SEED/debug/deps" -maxdepth 1 -type f ! -name '*.o' -exec sh -c 'exec cp -c "$@" "$0"' "$TEST_TARGET/debug/deps/" {} + || seeded=0
    if (( seeded )); then
      OWN="$(cargo metadata --no-deps --offline --format-version 1 | python3 -c 'import json,sys; print(" ".join(p["name"] for p in json.load(sys.stdin)["packages"]))')"
      [[ -n "$OWN" ]] || { rm -rf "$TEST_TARGET"; echo "cargo metadata gave no packages; the seed would test stale binaries" >&2; exit 1; }
      for name in $OWN; do
        rm -rf "$TEST_TARGET"/debug/.fingerprint/"$name"-???????????????? "$TEST_TARGET"/debug/build/"$name"-????????????????
      done
      # CMake refuses a build folder that moved; a third-party build script that ever reruns configures afresh.
      find "$TEST_TARGET/debug/build" -name CMakeCache.txt -delete
      echo "test target cloned from $SEED; Heimdall's crates rebuild" >>"$RUN/times"
    else rm -rf "$TEST_TARGET"; fi
  fi
fi

# Build jobs: every core, in each lane (Toby, 4 Dec 11:42: "Why the fuck do we have priorities?"; no caps unless he asks).
if [[ -n "${HEIMDALL_JOBS:-}" ]]; then JOBS="$HEIMDALL_JOBS" WHY="HEIMDALL_JOBS"
else JOBS="$(sysctl -n hw.ncpu)" WHY="every core"; fi
LANE_JOBS=$JOBS
export CARGO_BUILD_JOBS="$LANE_JOBS"
echo "jobs: $JOBS ($WHY), $LANE_JOBS per lane; nice: $(ps -o nice= -p $$ | tr -d ' ')" >> "$RUN/times"

now() { python3 -c 'import time; print(time.time())'; }
since() { python3 -c "print(f'{$(now) - $1:.0f} s')"; }
# step NAME COMMAND...: log to $RUN/NAME.log, record its wall time or its failure.
step() {
  local name=$1 start; shift; start=$(now)
  if "$@" >"$RUN/$name.log" 2>&1; then echo "$name: $(since "$start")" >>"$RUN/times"
  else echo "$name: $(since "$start") FAILED" >>"$RUN/times"; echo "$name" >>"$RUN/failed"; return 1; fi
}
# nextest NAME ARGS...: one nextest run, its JUnit report kept beside its log. nextest writes the report into its
# store, target/nextest/ under the checkout whatever CARGO_TARGET_DIR says (.config/nextest.toml), and each run
# replaces it; nextest runs one after another here, so each report is moved before the next starts.
JUNIT="$PWD/target/nextest/default/junit.xml"
nextest() {
  local name=$1; shift
  local status=0
  check_game_session || { echo "$name-game-active" >>"$RUN/failed"; return 1; }
  rm -f "$JUNIT"
  step "$name" "${TESTENV[@]}" cargo nextest run "$@" || status=1
  if [[ -f "$JUNIT" ]]; then mv "$JUNIT" "$RUN/$name.junit.xml"; fi
  return $status
}

# Private RAM disk for test temp files: 20 GiB of address space; memory is used only
# as tests write (about 0.5 GB for the suite) and freed on detach. Hidden from Finder,
# detached on every exit path.
RAM_DEV="" RAM_MNT="" GPU_HELD=0
cleanup() {
  if [[ -n "$RAM_MNT" ]]; then diskutil unmount force "$RAM_MNT" >/dev/null 2>&1 || true; rmdir "$RAM_MNT" 2>/dev/null || true; fi
  if [[ -n "$RAM_DEV" ]]; then diskutil eject "$RAM_DEV" >/dev/null 2>&1 || true; fi
  if (( GPU_HELD )) && [[ "$(cat "$GPU_LOCK" 2>/dev/null)" == *" pid $$ "* ]]; then rm -f "$GPU_LOCK"; fi
  rm -f "$LOCK.info"
}
trap cleanup EXIT
RAM_DEV="$(diskutil image attach --noMount ram://41943040 | awk 'NR==1{print $1}')"
newfs_apfs -v HeimdallCheck "$RAM_DEV" >/dev/null
VOLUME=""
for _ in $(seq 50); do
  VOLUME="$(diskutil list | awk -v d="${RAM_DEV#/dev/}" '/^\/dev\//{f=0} /Physical Store/ && $NF==d {f=1} f && /APFS Volume/ && !n {print $NF; n=1}')"
  [[ -n "$VOLUME" ]] && break
  sleep 0.2
done
[[ -n "$VOLUME" ]] || { echo "RAM disk volume did not appear on $RAM_DEV" >&2; exit 1; }
RAM_MNT="$(mktemp -d /tmp/heimdall-check-ram.XXXXXX)"
diskutil mount -mountOptions nobrowse -mountPoint "$RAM_MNT" "$VOLUME" >/dev/null
mkdir -p "$RAM_MNT/tmp"
TESTENV=(env TMPDIR="$RAM_MNT/tmp/" CARGO_TARGET_DIR="$TEST_TARGET")

# Opt-in numerical upgrade gate. Default workspace tests never load Drama 3.
if [[ "${HEIMDALL_CHECK_DRAMA3:-0}" == 1 ]]; then
  DRAMA_LAB="${HEIMDALL_DRAMA3_LAB:-$PWD/lab/drama3}"
  # One GPU lock for every worktree: the main checkout's target folder.
  lockf -k "${HEIMDALL_GPU_LOCK:-$(cd "$(git rev-parse --git-common-dir)/.." && pwd)/target/.gpu-measure.lock}" \
    python3 -B scripts/drama3_gate.py --lab "$DRAMA_LAB" --output "$RUN/drama3-gate.json"
fi

# The Python tests of the build, release and voice scripts: seconds, so every mode runs them all.
script_tests() {
  local status=0
  step drama3-contract python3 -B -m unittest discover -s crates/speak/drama3 -p test_sidecar.py || status=1
  step drama3-preparation python3 -B scripts/test_drama3_prepare.py || status=1
  step drama3-asr python3 -B scripts/test_drama3_asr.py || status=1
  step ack-clips python3 -B scripts/test_ack_clips.py || status=1   # install-time ack generation (voice lane, 22 Oct)
  step release-docs python3 scripts/test_release_docs.py || status=1
  step release-verify-rules python3 -B scripts/test_verify_release_candidate.py || status=1   # Floating Islands bundle content (night 1022)
  step public-bundle-rules python3 -B scripts/test_check_public_bundle.py || status=1   # no build-machine paths (VM finding P-03)
  step public-split-rules python3 -B scripts/test_check_public_split.py || status=1   # private text never in the public layer (14 Nov)
  [[ ! -f scripts/test_public_overlay.py ]] || step public-overlay-rules python3 -B scripts/test_public_overlay.py || status=1   # the public install guide and Install sections (4 Dec)
  step affected-crates python3 -B scripts/test_affected_crates.py || status=1
  step dialog-watch python3 -B scripts/test_dialog_watch.py || status=1   # system dialogs during unattended runs (14 Nov)
  step check-lock python3 -B scripts/test_check_lock.py || status=1
  step gpu-lock python3 -B scripts/test_gpu_lock_stale.py || status=1
  step build-profile python3 -B scripts/test_build_profile.py || status=1   # the short build for his install, the long one for a release
  step install-watchdog zsh scripts/test_install_watchdog.sh || status=1   # stale marks never roll back (incident 12 Nov 15:47)
  step move-heimdall bash scripts/test_move_heimdall.sh || status=1   # t3native: the one-folder move (manifest, verify, refusals)
  [[ ! -f scripts/test_rename_t3_data.sh ]] || step rename-t3-data bash scripts/test_rename_t3_data.sh || status=1   # the rename of 4 Dec: status, dry run, rollback on fake homes
  [[ -f lab/rename-1204/test_runbook.sh ]] && { step rename-runbook zsh lab/rename-1204/test_runbook.sh || status=1; }   # the rename install's blocks in fake homes
  step model-test-selection python3 -B scripts/test_model_tests.py || status=1   # the full check's model step
  step speaker-fetch python3 -B crates/speakers/scripts/test_fetch_models.py || status=1   # models only; test data on request (Foster item 11)
  step bundle-models python3 -B scripts/test_bundle_models.py && python3 -B scripts/test_pinned_models.py || status=1   # pinned models (30 Nov)   # clones and the Drama engine stamp (14 Nov)
  return $status
}
# The public edition's gates, built with its feature (docs/editions.md); the suite is the personal edition. t3 for its
# task default, which names no vendor in the public edition (`workers::catalog_default`).
PUBLIC=(-p app -p agent -p listen -p t3 --no-default-features --features app/public)
PUBLIC_TESTS='test(edition) | test(the_public) | test(the_prompt_s_worked) | test(the_prompt_names) | test(installed_tests) | test(relay_prompt) | test(one_general_prompt) | test(every_skill_in_the_repository) | test(the_release_check) | test(no_general_skill_names)'
# ---- t3native ---- The third edition, Heimdall T3 (docs/editions.md), built with its feature: every test of the crates
# its feature reaches (the app's `t3native` fans out to each of them). Tests that cannot hold there are ignored in that
# build only, each with its reason (`cfg_attr(feature = "t3native", ignore = …)`).
T3NATIVE=(-p app -p agent -p decide -p t3 -p ui -p keychain -p heimdall-home -p heimdall-emergency -p heimdall-journal --features app/t3native)
T3NATIVE_CRATES='app|agent|decide|t3|ui|keychain|heimdall-home|heimdall-emergency|heimdall-journal'
# ---- end t3native ----
# ---- public-t3 (t3pub/edition, 28 Nov) ---- The public edition as it ships from 0.2: `public` + `relay-only`
# (docs/editions.md, "The parts of t3native"), the same gates as `public-edition` plus the relay-only and alpha.2
# migration tests (`public_t3`, `alpha2` in their names), and its bundle rule (scripts/test_check_public_bundle.py).
PUBLIC_RELAY=(-p app -p agent -p t3 -p ui -p heimdall-emergency -p heimdall-journal --no-default-features --features app/public,app/relay-only)
PUBLIC_RELAY_TESTS="$PUBLIC_TESTS | test(public_t3) | test(alpha2) | test(relay_only)"
PUBLIC_RELAY_CRATES='app|agent|t3|ui|heimdall-emergency|heimdall-journal'
# Every edition's real app binary, type-checked without `cfg(test)` (28 Nov: a production call to a function left under
# `#[cfg(test)]` passed every test build and no app could be built).
app_bins() {
  local f status=0
  for f in "" "--features app/t3native" "--no-default-features --features app/public" "--no-default-features --features app/public,app/relay-only"; do
    echo "== app binary: ${f:-default features}"
    "${TESTENV[@]}" cargo check -p app --bin heimdall $f || status=1
  done
  return $status
}
# ---- end public-t3 ----
# With spare cores (more than two jobs), the doctests and the public edition's build run while the suite runs: they
# start once the suite's nextest has built and starts its tests (cargo locks the target folder, so earlier they would
# only queue behind it, or hold it back), and the public build takes half the jobs. A step this skipped (the suite
# ended without starting) runs after the suite as before. Arguments: 1 to build the public edition, then the doctests'
# -p list (none: no doctests).
beside_suite() {
  local public=$1 status=0; shift
  until grep -q '^ *Starting ' "$RUN/tests.log" 2>/dev/null; do
    grep -q '^tests: ' "$RUN/times" && return 0
    sleep 1
  done
  if (( $# )); then step doctests "${TESTENV[@]}" cargo test "$@" --doc || status=1; fi
  if (( public )); then
    CARGO_BUILD_JOBS=$(( JOBS > 3 ? JOBS / 2 : 1 )) step public-build "${TESTENV[@]}" cargo nextest run "${PUBLIC[@]}" --no-run || status=1
  fi
  return $status
}
ran() { grep -q "^$1: " "$RUN/times"; }
# The public edition's gates in the short full run: only when the change since Toby's last install touches public code
# (a `public` or `relay-only` cfg, the edition module, or the public build and split scripts). No install tag: run them.
public_changed() {
  local since file
  since="$(git describe --tags --match 'installed-t3-*' --abbrev=0 HEAD 2>/dev/null)" || return 0
  while IFS= read -r file; do
    case "$file" in
      crates/app/src/edition.rs|scripts/*public*|crates/app/Cargo.toml|Cargo.toml|Cargo.lock) return 0 ;;
      *.rs) [[ -f "$file" ]] && grep -qE 'feature = "(public|relay-only)"' "$file" && return 0 ;;
    esac
  done < <(git diff --name-only "$since" HEAD)
  return 1
}
# Every step runs even after another fails, so one run reports every failure. The script tests need no build and
# run from the start.
run_tests() {
  local status=0 scripts beside=""
  script_tests & scripts=$!
  # Splash (crates/splash) turns on serde_json's preserve_order (it and llguidance need template key order). Built in
  # one invocation with the rest, that feature would reorder every JSON object Heimdall writes, so Splash is tested on
  # its own, as scripts/bundle.sh builds it (`serde_order_tests` in crates/app guards the rest).
  local public=1
  if [[ "$MODE" == full ]] && (( ! RELEASE )) && ! public_changed; then
    public=0; echo "public-edition: skipped (no public code changed since $(git describe --tags --match 'installed-t3-*' --abbrev=0 HEAD 2>/dev/null); scripts/check.sh --release runs it)" >>"$RUN/times"
  fi
  step test-build "${TESTENV[@]}" cargo nextest run --workspace --exclude splash --no-run || status=1
  if (( JOBS > 2 )); then beside_suite "$public" --workspace --exclude splash & beside=$!; fi
  nextest tests --workspace --exclude splash --no-fail-fast --final-status-level slow || status=1
  nextest splash-tests -p splash --no-fail-fast --final-status-level slow || status=1
  if [[ -n "$beside" ]]; then wait "$beside" || status=1; fi
  if ! ran doctests; then   # nextest skips doctests
    step doctests "${TESTENV[@]}" cargo test --workspace --exclude splash --doc || status=1
  fi
  if (( public )); then
    nextest public-edition "${PUBLIC[@]}" -E "$PUBLIC_TESTS" || status=1
    nextest public-relay-edition "${PUBLIC_RELAY[@]}" -E "$PUBLIC_RELAY_TESTS" --no-fail-fast || status=1   # public-t3
  fi
  nextest t3native-edition "${T3NATIVE[@]}" --no-fail-fast --final-status-level slow || status=1   # t3native: his install
  step app-bins app_bins || status=1   # public-t3
  wait "$scripts" || status=1
  return $status
}
# The day loop: only the crates the change can reach. The full run above still runs before every install.
run_change() {
  local status=0 crates scripts beside=""
  script_tests & scripts=$!
  crates="$(python3 -B scripts/affected_crates.py "$BASE" 2>"$RUN/affected.log")" || { echo affected-selection >>"$RUN/failed"; wait "$scripts"; return 1; }
  echo "affected: $(echo $crates)" >>"$RUN/times"
  if [[ "$crates" == ALL ]]; then wait "$scripts" || status=1; run_tests || status=1; return $status; fi
  if [[ -n "$crates" ]]; then
    local packages=() rest=() splash=0 name public=0 t3n=0 pubrelay=0
    for name in $crates; do if [[ "$name" == splash ]]; then splash=1; else packages+=(-p "$name"); rest+=("$name"); fi; done
    [[ " ${rest[*]:-} " =~ \ (app|agent|listen|t3)\  ]] && public=1
    [[ " ${rest[*]:-} " =~ \ ($T3NATIVE_CRATES)\  ]] && t3n=1   # t3native
    [[ " ${rest[*]:-} " =~ \ ($PUBLIC_RELAY_CRATES)\  ]] && pubrelay=1   # public-t3
    # Doctests exist only in libraries (app is a binary).
    local libs=() lib
    for lib in $(cargo metadata --no-deps --offline --format-version 1 | python3 -c 'import json,sys; print(" ".join(p["name"] for p in json.load(sys.stdin)["packages"] if any("lib" in t["kind"] for t in p["targets"])))'); do
      [[ " ${rest[*]:-} " == *" $lib "* ]] && libs+=(-p "$lib")
    done
    if (( ${#packages[@]} )); then
      # The app's fixture-Pi tests run under agent's test guardian binary, which `-p app` alone never builds (a
      # fresh worktree failed them on 12 Dec; bug note 2026-12-04T02-10-00). The full run builds it with agent's tests.
      if [[ " ${rest[*]} " == *" app "* ]]; then step agent-runtime "${TESTENV[@]}" cargo build -p agent --bin heimdall-agent-runtime || status=1; fi
      if (( JOBS > 2 )); then beside_suite "$public" ${libs[@]+"${libs[@]}"} & beside=$!; fi
      nextest tests "${packages[@]}" --no-fail-fast --final-status-level slow || status=1
      if [[ -n "$beside" ]]; then wait "$beside" || status=1; fi
      if (( ${#libs[@]} )) && ! ran doctests; then step doctests "${TESTENV[@]}" cargo test "${libs[@]}" --doc || status=1; fi
    fi
    if (( splash )); then nextest splash-tests -p splash --no-fail-fast --final-status-level slow || status=1; fi
    if (( public )); then nextest public-edition "${PUBLIC[@]}" -E "$PUBLIC_TESTS" || status=1; fi
    if (( t3n )); then nextest t3native-edition "${T3NATIVE[@]}" --no-fail-fast --final-status-level slow || status=1; fi   # t3native
    if (( pubrelay )); then nextest public-relay-edition "${PUBLIC_RELAY[@]}" -E "$PUBLIC_RELAY_TESTS" --no-fail-fast || status=1; step app-bins app_bins || status=1; fi   # public-t3
  fi
  wait "$scripts" || status=1
  return $status
}
# The model tests (`#[ignore = "model: ..."]`, scripts/model_tests.py): the default suite runs no model inference, and
# the full check runs every one of them, after both lanes, one at a time, under the GPU lock every agent on this Mac
# shares (Assistant/Temp/gpu-lock: created with the holder's name, polled every 2 minutes while someone else holds it;
# a lock whose holder pid is dead is removed straight away, by scripts/gpu_lock_stale.sh).
# Stopped on any measured swap growth (Toby's rules: one heavy GPU job at a time; no swap growth).
VAULT_TEMP="$(cd "$(git rev-parse --git-common-dir)/.." && pwd)/../../Assistant/Temp"
[[ -d "$VAULT_TEMP" ]] || VAULT_TEMP="$PWD/target"   # a checkout outside Toby's Vault
GPU_LOCK="${HEIMDALL_GPU_LOCK_FILE:-$VAULT_TEMP/gpu-lock}"
swap_kib() { sysctl -n vm.swapusage | awk '{sub("M", "", $6); printf "%.0f\n", $6*1024}'; }
kill_tree() { local child; for child in $(pgrep -P "$1"); do kill_tree "$child"; done; kill -TERM "$1" 2>/dev/null || true; }
model_tests() {
  local filter splash waited=0 status=0
  filter="$(python3 -B scripts/model_tests.py)" && splash="$(python3 -B scripts/model_tests.py --splash)" \
    || { echo model-tests >>"$RUN/failed"; return 1; }
  if [[ -z "$filter$splash" ]]; then echo "model-tests: none marked" >>"$RUN/times"; return 0; fi
  until ( set -o noclobber; echo "check.sh pid $$ ($PWD, $(date '+%H:%M:%S'), $RUN)" > "$GPU_LOCK" ) 2>/dev/null; do
    # A holder that died (a killed scorer, a crashed check) frees it at once, instead of after an hour.
    if scripts/gpu_lock_stale.sh "$GPU_LOCK" 2>>"$RUN/times"; then continue; fi
    if (( waited >= ${HEIMDALL_GPU_WAIT_S:-3600} )); then
      echo "model-tests: GPU lock $GPU_LOCK still held after $waited s by: $(cat "$GPU_LOCK" "$GPU_LOCK/owner.json" 2>/dev/null)" >>"$RUN/times"
      echo model-tests >>"$RUN/failed"; return 1
    fi
    sleep 120; waited=$((waited + 120))
  done
  GPU_HELD=1
  local swap0 job name args
  swap0=$(swap_kib)
  echo "model-tests: starting swap $swap0 KiB" >>"$RUN/times"
  for name in model-tests model-tests-splash; do
    if [[ "$name" == model-tests ]]; then [[ -n "$filter" ]] || continue; args=(--workspace --exclude splash -E "$filter")
    else [[ -n "$splash" ]] || continue; args=(-p splash -E "$splash"); fi
    nextest "$name" "${args[@]}" --run-ignored only --test-threads 1 --no-tests warn --no-fail-fast --final-status-level slow & job=$!
    while kill -0 "$job" 2>/dev/null; do
      if (( $(swap_kib) > swap0 )); then
        echo "$name: stopped, swap grew from $swap0 KiB to $(swap_kib) KiB" >>"$RUN/times"; status=1; kill_tree "$job"; break
      fi
      sleep 2
    done
    wait "$job" || status=1
    if (( $(swap_kib) > swap0 )); then status=1; break; fi
  done
  echo "model-tests: final swap $(swap_kib) KiB" >>"$RUN/times"
  rm -f "$GPU_LOCK"; GPU_HELD=0
  return $status
}
run_candidate() {
  local profile=fast; (( RELEASE )) && profile=release   # the short one for his install, the long one for a release
  step candidate-build env CARGO_TARGET_DIR="$CANDIDATE_TARGET" HEIMDALL_BUILD_PROFILE=$profile scripts/bundle.sh --edition personal &&   # Toby's install (docs/editions.md)
  { check_game_session || { echo "candidate-verify-game-active" >>"$RUN/failed"; return 1; }; } &&
  step candidate-verify python3 scripts/verify_release_candidate.py \
    --evidence "dist/check-$(git rev-parse --short HEAD)-$STAMP" --lab "$RUN/candidate-lab"
}

START=$(now)
touch "$RUN/.started"
# --models: only the model tests, as the full check runs them (to rerun them after a full check they could not finish).
TESTS=""
if [[ "$MODE" == --change ]]; then run_change & TESTS=$!; elif [[ "$MODE" != --models ]]; then run_tests & TESTS=$!; fi
CANDIDATE=""
if [[ "$MODE" == full ]]; then run_candidate & CANDIDATE=$!; fi
STATUS=0
if [[ -n "$TESTS" ]]; then wait "$TESTS" || STATUS=1; fi
if [[ -n "$CANDIDATE" ]]; then wait "$CANDIDATE" || STATUS=1; fi
if [[ "$MODE" == full || "$MODE" == --models ]]; then model_tests || STATUS=1; fi

cat "$RUN/times"
grep -h -E '^ +Summary' "$RUN"/*tests.log "$RUN"/public-edition.log "$RUN"/t3native-edition.log "$RUN"/public-relay-edition.log "$RUN"/model-tests*.log 2>/dev/null || true
if [[ -s "$RUN/candidate-verify.log" ]]; then
  tail -1 "$RUN/candidate-verify.log" | python3 -c 'import json,sys; r=json.loads(sys.stdin.read()); print("candidate", r["source_commit"][:7], "verified; tree sha256", r["bundle_tree_sha256"][:16])' 2>/dev/null || true
fi
echo "total: $(since "$START") (logs: $RUN)" | tee -a "$RUN/times"
# The shared test target only grows (17 Nov: 45 GB written by one day's checks; 51 GB of incremental caches pruned by
# hand that morning). Every run ends by dropping the incremental caches it did not touch: an untouched crate needs
# none for this commit, and a later change to it compiles that crate once without one. The test binaries and
# fingerprints stay, so the next check of the same commit rebuilds nothing.
if [[ -d "$TEST_TARGET/debug/incremental" ]]; then
  before_kb=$(du -sk "$TEST_TARGET/debug/incremental" 2>/dev/null | cut -f1)
  find "$TEST_TARGET/debug/incremental" -mindepth 1 -maxdepth 1 -type d ! -newer "$RUN/.started" -exec rm -rf {} + 2>/dev/null || true
  after_kb=$(du -sk "$TEST_TARGET/debug/incremental" 2>/dev/null | cut -f1)
  echo "incremental caches pruned: $(( (${before_kb:-0} - ${after_kb:-0}) / 1024 )) MB" | tee -a "$RUN/times"
fi
if (( STATUS )) || [[ -s "$RUN/failed" ]]; then
  while read -r name; do echo "--- $name failed; end of $RUN/$name.log"; tail -30 "$RUN/$name.log"; done <"$RUN/failed"
  echo "FAILED: $(tr '\n' ' ' <"$RUN/failed" 2>/dev/null) (${MODE#--}$( (( RELEASE )) && echo " release"), $COMMIT$DIRTY)" >"$RUN/result"
  echo 'CHECK FAILED' >&2
  exit 1
fi
echo "PASSED (${MODE#--}$( (( RELEASE )) && echo " release"), $COMMIT$DIRTY)" >"$RUN/result"
echo 'CHECK PASSED'
