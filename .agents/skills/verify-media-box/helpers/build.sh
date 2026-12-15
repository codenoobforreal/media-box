#!/usr/bin/env bash
# Build both CLI binaries into the external target dir and prove they start.
# This is the "launch" step for verification: the tools are short-lived CLIs.
set -euo pipefail
source "$(dirname "$0")/common.sh"

cd "$ROOT"
echo "CARGO_TARGET_DIR=$TARGET_DIR"
# Drop this workspace's own build artifacts first so cargo cannot report the
# binaries as fresh while they still predate the current sources.
cargo clean --target-dir "$TARGET_DIR" -p media-box-core -p media-box -p image-convert >/dev/null 2>&1 || true
cargo build --manifest-path "$ROOT/Cargo.toml" --target-dir "$TARGET_DIR"

if [ ! -x "$MEDIA_BOX" ]; then
  echo "FAIL: missing binary $MEDIA_BOX" >&2
  exit 1
fi
if [ ! -x "$IMAGE_CONVERT" ]; then
  echo "FAIL: missing binary $IMAGE_CONVERT" >&2
  exit 1
fi

# Readiness = both binaries execute from this location (exit 0, expected banner).
"$MEDIA_BOX" --version
"$IMAGE_CONVERT" --list-formats >/dev/null

echo "OK media-box:      $MEDIA_BOX"
echo "OK image-convert:  $IMAGE_CONVERT"
