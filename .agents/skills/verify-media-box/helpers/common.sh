#!/usr/bin/env bash
# Shared path resolution for verify-media-box helpers. Source this file; do not run it directly.

_COMMON_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$_COMMON_DIR/../../../.." && pwd)"

# Verification binaries are built outside the repo (same convention as scripts/gate.sh).
# Workspace target/ binaries once exited 5 because the workspace folder carried a
# Low Mandatory Level label; fixed via: icacls <repo> /setintegritylevel "(OI)(CI)Medium".
TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/media-box-target}"
export CARGO_TARGET_DIR="$TARGET_DIR"
BIN_DIR="$TARGET_DIR/debug"

case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) EXE=".exe" ;;
  *) EXE="" ;;
esac

MEDIA_BOX="$BIN_DIR/media-box$EXE"
IMAGE_CONVERT="$BIN_DIR/image-convert$EXE"

ARTIFACTS_DIR="$ROOT/artifacts/verify-media-box"
SCRATCH_ROOT="$ROOT/.verify-scratch"
