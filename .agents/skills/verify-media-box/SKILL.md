---
name: verify-media-box
description: Drive the media-box and image-convert command-line tools against real files to prove user-facing behavior in this repo. Use when verifying media-box video-compress (VMAF-targeted SVT-AV1 encoding, resolution/fps/GOP options, verbose report, command archival, batch directory scanning) or image-convert (batch image conversion, dry-run, overwrite, collisions, metadata). Includes launch/doctor recipes, evidence standards, cleanup, and a feature map.
---

# Verify media-box

This repo ships two short-lived command-line tools. It has no web UI, server, database, or auth.

- `media-box video-compress`: VMAF-targeted compression to AV1 (SVT-AV1). It needs `ffmpeg` with `libsvtav1` and `libvmaf`, plus `ffprobe` on `PATH`.
- `image-convert`: pure-Rust batch image converter for png, jpg, jpeg, gif, webp, and bmp. It needs no external binaries.

"Launch" for a CLI means build the binaries once. "Drive" means run a command against real files in a disposable scratch directory and capture stdout, stderr, exit code, and filesystem side effects. Run every command from the repo root (`C:/project/media-box`). Git Bash on Windows is supported, and all helpers detect `.exe`.

## Launch

```bash
bash .agents/skills/verify-media-box/helpers/build.sh
```

The helper runs `cargo build` into an external target directory and prints the two binary paths. The directory comes from `CARGO_TARGET_DIR` and defaults to `$HOME/.cache/media-box-target`. Export your own value to override it. This matches the repo's own `scripts/gate.sh` convention, so verification never collides with workspace build output. On this machine the binaries are:

- `$HOME/.cache/media-box-target/debug/media-box.exe`
- `$HOME/.cache/media-box-target/debug/image-convert.exe`

Binaries under the workspace `target/` also run normally; this was verified on 2026-12-15. The earlier `exit 5` failure came from a `Low Mandatory Level` integrity label on the workspace folder. It was fixed with `icacls "C:\project\media-box" /setintegritylevel "(OI)(CI)Medium"`, which propagates to all children and future build output. If a binary exits 5 again, re-apply that command or keep using the external target directory, which is unaffected. Debug binaries are fine for verification: a 2-second fixture compresses in about 1 to 3 s.

Ready means both binaries execute from that location and print their identity:

- `"$HOME/.cache/media-box-target/debug/media-box.exe" --version` prints `media-box 0.1.0` and exits 0.
- `"$HOME/.cache/media-box-target/debug/image-convert.exe" --version` prints `image-convert 0.1.0` and exits 0.
- `"$HOME/.cache/media-box-target/debug/image-convert.exe" --list-formats` prints the format table and exits 0.

No seed data is needed. Video fixtures are generated on demand by `helpers/make-fixture.sh`. Image fixtures are copied from `crates/image-convert/tests/fixtures/`. There is no server process to keep alive, and the only thing to tear down is scratch files.

Shell state does not persist between tool calls. Define `S=...`, `A=...`, and `MB=...` inside the same command block that uses them.

## Doctor

```bash
bash .agents/skills/verify-media-box/helpers/doctor.sh
```

This check is read-only. It exits 0 and ends with `RESULT: healthy` only when all of these hold:

- The workspace version is readable from `Cargo.toml`.
- Both debug binaries exist, execute, report the expected version, and are newer than every crate source file.
- `ffmpeg` is on PATH with a `libsvtav1` encoder and a `libvmaf` filter.
- `ffprobe` is on PATH.
- The repo root is writable.

It also reports leftover scratch dirs and the existing evidence count.

Run `doctor.sh` first whenever a run misbehaves. A `[FAIL] ... exits 5` line means binaries under a `Low Mandatory Level` workspace or a blocked path were refused. Rebuild with `build.sh` into the external target directory. If you need workspace `target/` binaries, raise the workspace label with `icacls "C:\project\media-box" /setintegritylevel "(OI)(CI)Medium"`. A version mismatch or an "older than source" failure means the binaries are stale. Rebuild them, and do not drive stale binaries.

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
- Inspect any media file for codec, width, height, fps, frame count, bytes, and keyframe times:
  ```bash
  bash .agents/skills/verify-media-box/helpers/probe-media.sh "<file>"
  ```
- Capture a run:
  ```bash
  "$MB" video-compress -i "$S/in/sample.mp4" -o "$S/out" > "$A/stdout.txt" 2> "$A/stderr.txt"; echo "exit=$?" > "$A/exit.txt"
  ```
  Redirect stdout and stderr to files so the plain-text report for non-TTY runs is captured. Capture `$?` immediately after the command, before any other command runs.
- `media-box` output files are named `<stem>-<yymmddHHMMSS>.mp4` with a **UTC** timestamp. Resolve the produced file with a glob plus `ls -t`, for example `OUT=$(ls -t "$S"/out/sample-*.mp4 | head -1)`. Never use a hard-coded timestamp.
- `image-convert` input fixtures live in `crates/image-convert/tests/fixtures/`, for example `photo_mountain.png`, `photo_desert.jpg`, `photo_rock.jpg`, and `photo_nebula.jpg`. Copy them into scratch before converting.

## Evidence

Proof standards. A claim is verified only when all of the following hold:

- Exercise the real binaries against real files through their user-facing flags. `media-box` executes real ffmpeg, SVT-AV1, and libvmaf. `image-convert` really decodes and re-encodes. There are no test-only switches or mock modes. Do not invent any.
- Capture the action and the resulting state: the exact command, stdout, stderr, exit code, and independent side-effect checks. Side-effect checks include the output file existing, its name shape, probe facts from `probe-media.sh` or `ffprobe`, directory listings, and the original files staying untouched.
- Exit code alone is not proof. `media-box` exits 0 even when files fail inside a batch. `image-convert` exits 0 when every file is skipped or nothing matched. Always assert the summary counts (`成功 N · 失败 M`, `总计 N 个：成功 A，跳过 B，失败 C，计划 D`) and the filesystem state.
- Piped output is width-limited. `media-box` wraps or truncates at about 100 columns, and `image-convert` at 120 columns, so long paths and parameter lines end in `…`. Assert stable substrings and read exact values from files (`--commands-file`, ffprobe output), not from truncated tails.
- Put artifacts in `artifacts/verify-media-box/<feature-id>/` using the file names listed in the feature file, for example `stdout.txt`, `stderr.txt`, `exit.txt`, `probe.txt`, `commands.txt`, and `command.txt`. Record the feature ID and entry point with every artifact. If the feature file asks for it, write the exact command into `command.txt`.
- If a precondition cannot be met, report the failure with the attempted command and the unmet precondition. Never substitute a different entry point and call it verified.

## Cleanup

```bash
bash .agents/skills/verify-media-box/helpers/cleanup.sh <run-id>
```

The helper removes `.verify-scratch/<run-id>` and stops any PIDs listed in `.verify-scratch/<run-id>/pids`. If you background a run, append its PID there with `... & echo $! >> "$S/pids"`. Cleanup never deletes `artifacts/`. Run cleanup after every proof attempt, including failed iterations, so broken attempts do not strand scratch files. Never kill by process name (`media-box.exe`, `ffmpeg.exe`). Normal completion and a single Ctrl+C leave no child processes, and `media-box` removes its own `%TEMP%/media-box-<pid>` directory. After cleanup, confirm the evidence still exists with `ls -la artifacts/verify-media-box/<feature-id>/`.

## Helpers

All helpers are invoked as `bash .agents/skills/verify-media-box/helpers/<name>`. They resolve the repo root from their own location.

| Helper | Invocation | Purpose |
|---|---|---|
| `build.sh` | `bash .agents/skills/verify-media-box/helpers/build.sh` | Build both binaries into the external target dir, prove they run, and print their paths. This is the launch step. |
| `doctor.sh` | `bash .agents/skills/verify-media-box/helpers/doctor.sh` | Run a read-only readiness check: binaries, version, freshness, ffmpeg and ffprobe capabilities, writability. Exit 0 means healthy. |
| `make-fixture.sh` | `bash .agents/skills/verify-media-box/helpers/make-fixture.sh <out.mp4> [seconds]` | Generate a synthetic 320x240@24 H.264 clip for compression tests. The default length is 2 s. |
| `probe-media.sh` | `bash .agents/skills/verify-media-box/helpers/probe-media.sh <file>` | Print codec, dimensions, fps, frame count, bytes, and video keyframe timestamps for evidence. |
| `cleanup.sh` | `bash .agents/skills/verify-media-box/helpers/cleanup.sh <run-id>` | Remove one run's scratch dir and stop its recorded PIDs. Keep `artifacts/`. |
| `common.sh` | sourced by the scripts above | Resolve shared paths. Do not execute it directly. |

## Feature map

The maintained verification map is [`features/README.md`](features/README.md):

- [`video-compress`](features/video-compress.md): single-file compression, default output location, explicit `-o`, AV1 output, empty input, and invalid arguments.
- [`video-compress-options`](features/video-compress-options.md): resolution, fps, and GOP tuning, `--verbose` report, `--commands-file` archival, and collision behavior.
- [`batch-scan`](features/batch-scan.md): directory recursion with `-d`, repeated `-i` dedupe, partial failures in mixed batches, and empty input.
- [`image-convert`](features/image-convert.md): dry-run planning, conversion with mirrored output dirs, skip and overwrite, collision suffixes, and missing `-f`.
- [`image-convert-options`](features/image-convert-options.md): format listing, JPEG quality effect, metadata listing, and invalid quality rejection.

After changing user-facing flags, output text, or file naming, update the map or regenerate it with `/maintain-verification-skill` so the recipes stay honest.
