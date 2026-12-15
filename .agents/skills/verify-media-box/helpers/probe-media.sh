#!/usr/bin/env bash
# Print ffprobe facts used as evidence for a produced media file.
# Usage: probe-media.sh <file>
set -euo pipefail

f="${1:?usage: probe-media.sh <file>}"
if [ ! -f "$f" ]; then
  echo "probe-media: missing file: $f" >&2
  exit 1
fi

echo "file: $f"
echo "bytes: $(wc -c < "$f" | tr -d ' ')"
ffprobe -v error -select_streams v:0 \
  -show_entries stream=codec_name,width,height,r_frame_rate,avg_frame_rate,nb_frames:format=duration,size \
  -of default=nw=1 "$f"
keys="$(ffprobe -v error -select_streams v:0 -skip_frame nokey -show_entries frame=pts_time -of default=nw=1:nk=1 "$f" | tr -d '\r' | paste -sd ' ' -)"
echo "keyframes: ${keys:-none}"
