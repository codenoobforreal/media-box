---
name: verify-media-box
description: Drive the media-box and image-convert command-line tools against real files to prove user-facing behavior in this repo. Use when verifying media-box video-compress (VMAF-targeted SVT-AV1 encoding, resolution/fps/GOP options, verbose report, command archival, batch directory scanning) or image-convert (batch image conversion, dry-run, overwrite, collisions, metadata). Includes launch/doctor recipes, evidence standards, cleanup, and a feature map.
---

# Verify media-box

This repo ships two short-lived command-line tools; there is no web UI, server, database, or auth.

- `media-box video-compress` — VMAF-targeted compression to AV1 (SVT-AV1). Needs `ffmpeg` (with `libsvtav1` + `libvmaf`) and `ffprobe` on `PATH`.
- `image-convert` — pure-Rust batch image converter (png/jpg/jpeg/gif/webp/bmp). Needs no external binaries.

"Launch" for a CLI means build the binaries once; "drive" means run a command against real files in a disposable scratch directory and capture stdout, stderr, exit code, and filesystem side effects. Run every command from the repo root (`C:/project/media-box`; Git Bash on Windows is supported and all helpers detect `.exe`).

## Launch

```bash
bash .agents/skills/verify-media-box/helpers/build.sh
```

The helper runs `cargo build` into an external target directory (`CARGO_TARGET_DIR`, default `$HOME/.cache/media-box-target`; export your own to override) and prints the two binary paths. This matches the repo's own `scripts/gate.sh` convention so verification never collides with workspace build output. On this machine the binaries are:

- `$HOME/.cache/media-box-target/debug/media-box.exe`
- `$HOME/.cache/media-box-target/debug/image-convert.exe`

Binaries under the workspace `target/` also run normally (verified 2026-12-15). The earlier `exit 5` failure was caused by the workspace folder carrying a `Low Mandatory Level` integrity label; it was fixed with `icacls "C:\project\media-box" /setintegritylevel "(OI)(CI)Medium"`, which propagates to all children and future build output. If a binary ever exits 5 again, re-apply that command (or keep using the external target dir, which is unaffected). Debug binaries are fine for verification; a 2-second fixture compresses in ~1–3 s.

Ready means both binaries execute from that location and print their identity:

- `"$HOME/.cache/media-box-target/debug/media-box.exe" --version` → `media-box 0.1.0`, exit 0
- `"$HOME/.cache/media-box-target/debug/image-convert.exe" --version` → `image-convert 0.1.0`, exit 0
- `"$HOME/.cache/media-box-target/debug/image-convert.exe" --list-formats` → format table, exit 0

No seed data is needed. Video fixtures are generated on demand by `helpers/make-fixture.sh`; image fixtures are copied from `crates/image-convert/tests/fixtures/`. There is no server process to keep alive and nothing to tear down except scratch files.

Shell state does not persist between tool calls: define `S=...`, `A=...`, `MB=...` inside the same command block that uses them.

## Doctor

```bash
bash .agents/skills/verify-media-box/helpers/doctor.sh
```

Read-only. Exits 0 and ends with `RESULT: healthy` only when all of these hold: workspace version is readable from `Cargo.toml`; both debug binaries exist, execute, report the expected version, and are newer than every crate source file; `ffmpeg` is on PATH with a `libsvtav1` encoder and a `libvmaf` filter; `ffprobe` is on PATH; the repo root is writable. It also reports leftover scratch dirs and existing evidence count.

Run it first whenever a run misbehaves. A `[FAIL] ... exits 5` line means binaries under a `Low Mandatory Level` workspace (or a blocked path) were refused; rebuild with `build.sh` into the external target dir, and raise the workspace label with `icacls "C:\project\media-box" /setintegritylevel "(OI)(CI)Medium"` if workspace `target/` binaries are needed. A version mismatch or "older than source" failure means rebuild; do not drive stale binaries.

## Drive

The harness is the Bash CLI itself. Read [`features/README.md`](features/README.md) for the map, then follow the matching feature file for exact commands and expected observations. Conventions:

- Scratch (disposable, cleaned): `.verify-scratch/<run-id>/`
- Evidence (kept): `artifacts/verify-media-box/<feature-id>/`
- Binaries:
  ```bash
  MB="$HOME/.cache/media-box-target/debug/media-box.exe"
  IC="$HOME/.cache/media-box-target/debug/image-convert.exe"
  ```
- Generate a deterministic 320x240, 24 fps, 2 s H.264 fixture:
  ```bash
  bash .agents/skills/verify-media-box/helpers/make-fixture.sh "$S/in/sample.mp4"
  ```
- Inspect any media file (codec, width, height, fps, frame count, bytes, keyframe times):
  ```bash
  bash .agents/skills/verify-media-box/helpers/probe-media.sh "<file>"
  ```
- Capture a run:
  ```bash
  "$MB" video-compress -i "$S/in/sample.mp4" -o "$S/out" > "$A/stdout.txt" 2> "$A/stderr.txt"; echo "exit=$?" > "$A/exit.txt"
  ```
  Redirect stdout/stderr to files so the plain-text (non-TTY) report is captured; capture `$?` immediately after the command, before any other command runs.
- `media-box` output files are named `<stem>-<yymmddHHMMSS>.mp4` with a **UTC** timestamp; resolve the produced file with a glob plus `ls -t` (e.g. `OUT=$(ls -t "$S"/out/sample-*.mp4 | head -1)`), never with a hard-coded timestamp.
- `image-convert` input fixtures live in `crates/image-convert/tests/fixtures/` (e.g. `photo_mountain.png`, `photo_desert.jpg`, `photo_rock.jpg`, `photo_nebula.jpg`); copy them into scratch before converting.

## Evidence

Proof standards — a claim is only verified when all of the following hold:

- Exercise the real binaries against real files through their user-facing flags. `media-box` executes real ffmpeg/SVT-AV1/libvmaf; `image-convert` really decodes and re-encodes. There are no test-only switches or mock modes; do not invent any.
- Capture the action and the resulting state: exact command, stdout, stderr, exit code, and independent side-effect checks (output file exists, name shape, probe facts via `probe-media.sh`/`ffprobe`, directory listings, original files untouched).
- Exit code alone is not proof: `media-box` exits 0 even when files fail inside a batch, and `image-convert` exits 0 when every file is skipped or nothing matched. Always assert the summary counts (`成功 N · 失败 M`, `总计 N 个：成功 A，跳过 B，失败 C，计划 D`) and the filesystem state.
- Piped output is width-limited: `media-box` wraps/truncates at ~100 columns and `image-convert` at 120 columns, so long paths and parameter lines end in `…`. Assert stable substrings and read exact values from files (`--commands-file`, ffprobe output), not from truncated tails.
- Put artifacts in `artifacts/verify-media-box/<feature-id>/` using the file names listed in the feature file (for example `stdout.txt`, `stderr.txt`, `exit.txt`, `probe.txt`, `commands.txt`, `command.txt`). Record the feature ID and entry point used with every artifact (write the exact command into `command.txt` if the feature file asks for it).
- If a precondition cannot be met, report the failure with the attempted command and the unmet precondition. Never substitute a different entry point and call it verified.

## Cleanup

```bash
bash .agents/skills/verify-media-box/helpers/cleanup.sh <run-id>
```

Removes `.verify-scratch/<run-id>` and stops any PIDs listed in `.verify-scratch/<run-id>/pids` (if you background a run, append its PID there with `... & echo $! >> "$S/pids"`). It never deletes `artifacts/`. Run cleanup after every proof attempt, including failed iterations, so broken attempts do not strand scratch files. Never kill by process name (`media-box.exe`, `ffmpeg.exe`); normal completion and a single Ctrl+C leave no child processes, and `media-box` removes its own `%TEMP%/media-box-<pid>` directory. After cleanup, confirm the evidence still exists: `ls -la artifacts/verify-media-box/<feature-id>/`.

## Helpers

All helpers are invoked as `bash .agents/skills/verify-media-box/helpers/<name>` and resolve the repo root from their own location.

| Helper | Invocation | Purpose |
|---|---|---|
| `build.sh` | `bash .agents/skills/verify-media-box/helpers/build.sh` | Build both binaries into the external target dir, prove they run, print their paths (the "launch" step). |
| `doctor.sh` | `bash .agents/skills/verify-media-box/helpers/doctor.sh` | Read-only readiness check: binaries, version, freshness, ffmpeg/ffprobe capabilities, writability. Exit 0 = healthy. |
| `make-fixture.sh` | `bash .agents/skills/verify-media-box/helpers/make-fixture.sh <out.mp4> [seconds]` | Generate a synthetic 320x240@24 H.264 clip (default 2 s) for compression tests. |
| `probe-media.sh` | `bash .agents/skills/verify-media-box/helpers/probe-media.sh <file>` | Print codec, dimensions, fps, frame count, bytes, and video keyframe timestamps for evidence. |
| `cleanup.sh` | `bash .agents/skills/verify-media-box/helpers/cleanup.sh <run-id>` | Remove one run's scratch dir and stop its recorded PIDs; keeps `artifacts/`. |
| `common.sh` | sourced by the scripts above | Shared path resolution; not meant to be executed. |

## Feature map

The maintained verification map is [`features/README.md`](features/README.md):

- [`video-compress`](features/video-compress.md) — single-file compression, default output location, explicit `-o`, AV1 output, empty input and invalid arguments.
- [`video-compress-options`](features/video-compress-options.md) — resolution/fps/GOP tuning, `--verbose` report, `--commands-file` archival and collision behavior.
- [`batch-scan`](features/batch-scan.md) — directory recursion with `-d`, repeated `-i` dedupe, partial failures in mixed batches, empty input.
- [`image-convert`](features/image-convert.md) — dry-run planning, conversion with mirrored output dirs, skip/overwrite, collision suffixes, missing `-f`.
- [`image-convert-options`](features/image-convert-options.md) — format listing, JPEG quality effect, metadata listing, invalid quality rejection.

After changing user-facing flags, output text, or file naming, update the map or regenerate it with `/maintain-verification-skill` so the recipes stay honest.
