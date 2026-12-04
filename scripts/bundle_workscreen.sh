#!/bin/bash
# The work screen (14 Nov, docs/workscreen.md): build crates/computer/workscreen (Swift) and put its helper at
# Contents/Helpers/heimdall-workscreen (and its display holder and watcher) inside the given Heimdall.app, signed with the given identity under the app's
# identifier (plain nested code like the islands CLI: Heimdall starts it as its child, so it runs under Heimdall's
# Accessibility and Screen Recording). scripts/bundle.sh calls it before it signs the outer bundle; never installs or
# launches anything.
# Usage: scripts/bundle_workscreen.sh <Heimdall.app> <signing identity> [app bundle id]
set -euo pipefail
[[ $# -eq 2 || $# -eq 3 ]] || { echo 'Usage: scripts/bundle_workscreen.sh <Heimdall.app> <identity> [app id]' >&2; exit 1; }
BUNDLE="$1"
IDENTITY="$2"
APP_ID="${3:-dev.heimdall.app}"
cd "$(dirname "$0")/../crates/computer/workscreen"
# Three programs: the helper, the display holder (the only one that makes or removes virtual displays) and the
# session's watcher.
# ---- public-t3 ---- The public bundle names no build machine (scripts/check_public_bundle.py): its helper is built in
# its own folder with the checkout and the home mapped to /build, as bundle.sh maps Rust and C. The others as before.
FLAGS=()
if [[ "$APP_ID" == com.tobynoskillson.heimdall ]]; then
  FLAGS=(--scratch-path .build/public)
  for map in "$HOME=/build" "$(cd ../../.. && pwd)=/build/heimdall"; do
    FLAGS+=(-Xswiftc -file-prefix-map -Xswiftc "$map" -Xcc "-ffile-prefix-map=$map")
  done
fi
swift build -c release ${CARGO_BUILD_JOBS:+-j "$CARGO_BUILD_JOBS"} ${FLAGS[@]+"${FLAGS[@]}"}
BINS="$(swift build -c release --show-bin-path ${FLAGS[@]+"${FLAGS[@]}"})"
mkdir -p "$BUNDLE/Contents/Helpers"
for name in heimdall-workscreen heimdall-workscreen-displays heimdall-workscreen-watch; do
  cp "$BINS/$name" "$BUNDLE/Contents/Helpers/$name"
  # ---- public-t3 ---- the linker's debug entries name the object files' folders, which no prefix map reaches.
  [[ ${#FLAGS[@]} -eq 0 ]] || strip -S "$BUNDLE/Contents/Helpers/$name"
  codesign --force --sign "$IDENTITY" --identifier "$APP_ID" "$BUNDLE/Contents/Helpers/$name"
  codesign --verify --strict "$BUNDLE/Contents/Helpers/$name"
done
