#!/usr/bin/env bash
# Create a tiny deterministic video clip for verification (verification scaffolding only).
# Usage: make-fixture.sh <output.mp4> [seconds]   (default 2s, 320x240, 24fps, h264/yuv420p, no audio)
set -euo pipefail

out="${1:?usage: make-fixture.sh <output.mp4> [seconds]}"
secs="${2:-2}"

if ! command -v ffmpeg >/dev/null 2>&1; then
  echo "make-fixture: ffmpeg not on PATH" >&2
  exit 1
fi

mkdir -p "$(dirname "$out")"
ffmpeg -nostdin -hide_banner -loglevel error -y \
  -f lavfi -i "testsrc2=size=320x240:rate=24:duration=${secs}" \
  -c:v libx264 -preset veryfast -pix_fmt yuv420p -movflags +faststart \
  "$out"

echo "fixture: $out"
