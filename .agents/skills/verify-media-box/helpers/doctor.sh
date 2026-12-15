#!/usr/bin/env bash
# Read-only health check: is this checkout + toolchain worth driving?
# Usage: doctor.sh   (exit 0 = healthy, exit 1 = at least one failure)
set -uo pipefail
source "$(dirname "$0")/common.sh"

fails=0
pass() { printf '[PASS] %s\n' "$*"; }
fail() { printf '[FAIL] %s\n' "$*"; fails=$((fails + 1)); }

echo "media-box verification doctor"
echo "repo:   $ROOT"
echo "target: $TARGET_DIR"

expected_version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
if [ -n "$expected_version" ]; then
  pass "Cargo.toml workspace version: $expected_version"
else
  fail "cannot read workspace version from $ROOT/Cargo.toml"
fi

check_binary() { # <label> <binary> <expected "name version"> <probe args...>
  local label="$1" bin="$2" expected="$3"
  shift 3
  if [ ! -x "$bin" ]; then
    fail "$label missing or not executable: $bin (run: bash .agents/skills/verify-media-box/helpers/build.sh)"
    return
  fi
  local out code
  out="$("$bin" "$@" 2>&1)"
  code=$?
  if [ "$code" -eq 5 ]; then
    fail "$label at $bin exits 5 (Low Mandatory Level workspace or blocked path). Build with: bash .agents/skills/verify-media-box/helpers/build.sh ; to fix workspace target/ binaries: icacls \"$(cygpath -w "$ROOT" 2>/dev/null || printf '%s' "$ROOT")\" /setintegritylevel \"(OI)(CI)Medium\""
    return
  fi
  if [ "$code" -ne 0 ]; then
    fail "$label at $bin cannot start: '$(printf '%s' "$out" | head -1)' (exit $code)"
    return
  fi
  if [ -n "$expected" ]; then
    local first_line
    first_line="$(printf '%s' "$out" | head -1 | tr -d '\r')"
    if [ "$first_line" = "$expected" ]; then
      pass "$label runs: $first_line ($bin)"
    else
      fail "$label reports '$first_line', expected '$expected' (stale build? rebuild with build.sh)"
    fi
  else
    pass "$label runs: $bin"
  fi
}

check_binary "media-box" "$MEDIA_BOX" "media-box $expected_version" --version
check_binary "image-convert" "$IMAGE_CONVERT" "image-convert $expected_version" --version

if [ -x "$MEDIA_BOX" ] && [ -x "$IMAGE_CONVERT" ]; then
  stale=""
  for bin in "$MEDIA_BOX" "$IMAGE_CONVERT"; do
    if [ "$ROOT/Cargo.toml" -nt "$bin" ]; then
      stale="$ROOT/Cargo.toml"
    fi
    hit="$(find "$ROOT/crates" \( -name .tmp-tests -o -name target \) -prune -o -type f \( -name '*.rs' -o -name 'Cargo.toml' \) -newer "$bin" -print -quit 2>/dev/null)"
    if [ -n "$hit" ]; then
      stale="$hit"
    fi
  done
  if [ -n "$stale" ]; then
    fail "binaries are older than source $stale (rebuild: bash .agents/skills/verify-media-box/helpers/build.sh)"
  else
    pass "binaries are newer than all crate sources and Cargo.toml"
  fi
fi

if command -v ffmpeg >/dev/null 2>&1; then
  fv="$(ffmpeg -hide_banner -version 2>/dev/null | head -1 | tr -d '\r')"
  pass "ffmpeg on PATH: $(command -v ffmpeg) ($fv)"
  if ffmpeg -hide_banner -encoders 2>/dev/null | grep -q 'libsvtav1'; then
    pass "ffmpeg has libsvtav1 encoder"
  else
    fail "ffmpeg lacks libsvtav1 encoder (media-box cannot encode AV1)"
  fi
  if ffmpeg -hide_banner -filters 2>/dev/null | grep -q ' libvmaf '; then
    pass "ffmpeg has libvmaf filter"
  else
    fail "ffmpeg lacks libvmaf filter (media-box cannot measure VMAF)"
  fi
else
  fail "ffmpeg not on PATH (media-box needs ffmpeg with libsvtav1 + libvmaf)"
fi

if command -v ffprobe >/dev/null 2>&1; then
  pass "ffprobe on PATH: $(command -v ffprobe)"
else
  fail "ffprobe not on PATH (media-box metadata probing and verification probes need it)"
fi

if [ -w "$ROOT" ]; then
  pass "repo root writable (scratch and artifacts can be created)"
else
  fail "repo root not writable: $ROOT"
fi

# Informational: workspace target/ binaries exit 5 while the workspace folder carries Low IL.
root_win="$(cygpath -w "$ROOT" 2>/dev/null || printf '%s' "$ROOT")"
if command -v icacls >/dev/null 2>&1; then
  root_acl="$(icacls "$root_win" 2>/dev/null || true)"
  case "$root_acl" in
    *"Low Mandatory Level"*)
      echo "info: workspace root still has Low Mandatory Level (workspace target/ binaries will exit 5)"
      echo "      fix: icacls \"$root_win\" /setintegritylevel \"(OI)(CI)Medium\""
      ;;
    *)
      echo "info: workspace root integrity label is not Low (workspace target/ binaries can execute)"
      ;;
  esac
fi

if [ -d "$ARTIFACTS_DIR" ]; then
  echo "info: artifacts dir has $(find "$ARTIFACTS_DIR" -type f | wc -l | tr -d ' ') file(s): $ARTIFACTS_DIR"
else
  echo "info: artifacts dir not created yet: $ARTIFACTS_DIR"
fi
if [ -d "$SCRATCH_ROOT" ]; then
  echo "info: scratch leftovers: $(ls -1 "$SCRATCH_ROOT" 2>/dev/null | tr '\n' ' ')"
else
  echo "info: no scratch dir: $SCRATCH_ROOT"
fi

if [ "$fails" -eq 0 ]; then
  echo "RESULT: healthy"
  exit 0
fi
echo "RESULT: unhealthy ($fails failure(s))"
exit 1
