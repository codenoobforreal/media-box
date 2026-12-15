#!/usr/bin/env bash
# Tear down scratch state for one verification run. Never deletes proof artifacts.
# Usage: cleanup.sh <run-id>
set -euo pipefail
source "$(dirname "$0")/common.sh"

run="${1:?usage: cleanup.sh <run-id>}"
case "$run" in
  *[!A-Za-z0-9._-]*|.*|*..*)
    echo "cleanup: invalid run id: $run" >&2
    exit 2
    ;;
esac
scratch="$SCRATCH_ROOT/$run"

# Stop only processes this run recorded (run `... & echo $! >> "$S/pids"` if you background one).
if [ -f "$scratch/pids" ]; then
  while IFS= read -r pid; do
    case "$pid" in ''|*[!0-9]*) continue ;; esac
    if kill -0 "$pid" 2>/dev/null; then
      kill "$pid" 2>/dev/null || true
      echo "cleanup: stopped pid $pid (recorded in $scratch/pids)"
    fi
  done < "$scratch/pids"
fi

case "$scratch" in
  "$SCRATCH_ROOT"/*)
    if [ -d "$scratch" ]; then
      rm -rf -- "$scratch"
      echo "cleanup: removed scratch $scratch"
    else
      echo "cleanup: scratch already absent: $scratch"
    fi
    ;;
  *)
    echo "cleanup: refusing path outside $SCRATCH_ROOT" >&2
    exit 2
    ;;
esac
rmdir "$SCRATCH_ROOT" 2>/dev/null || true

if [ -d "$ARTIFACTS_DIR" ]; then
  count="$(find "$ARTIFACTS_DIR" -type f | wc -l | tr -d ' ')"
  echo "cleanup: evidence kept under $ARTIFACTS_DIR ($count files)"
else
  echo "cleanup: no evidence directory yet at $ARTIFACTS_DIR"
fi
