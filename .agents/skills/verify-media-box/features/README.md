# media-box verification map

This directory is the maintained source for verifying the user-facing behavior of media-box. Read this index before driving the tools. Then use the matching feature file as the recipe.

## Baseline preconditions

- Run every command from the repo root (`C:/project/media-box`, Git Bash on Windows).
- Build the binaries with `bash .agents/skills/verify-media-box/helpers/build.sh`. They live in the external target dir (`$HOME/.cache/media-box-target/debug`), which matches the repo's `scripts/gate.sh` convention. Workspace `target/` binaries also execute normally after the workspace integrity label was raised to Medium on 2026-12-15. The recipes use the external paths consistently.
- Set `MB="$HOME/.cache/media-box-target/debug/media-box.exe"` and `IC="$HOME/.cache/media-box-target/debug/image-convert.exe"` in the same command block that uses them.
- Use one scratch directory per run: `.verify-scratch/<run-id>/`, for example `.verify-scratch/video-compress/`. Use the feature ID as the run id unless a concurrent run needs a distinct one.
- Run `bash .agents/skills/verify-media-box/helpers/doctor.sh` and require exit 0 with `RESULT: healthy`. Healthy means the expected versions (`media-box 0.1.0` and `image-convert 0.1.0`), fresh binaries, ffmpeg with `libsvtav1` and `libvmaf`, and ffprobe on PATH.
- Generate video fixtures with `bash .agents/skills/verify-media-box/helpers/make-fixture.sh <out.mp4>`. Copy image fixtures from `crates/image-convert/tests/fixtures/`.
- Never drive an instance or binary that was not built and checked by this run.

## Driving conventions

- Start every recipe from the baseline state unless its preconditions say otherwise.
- Treat every command as literal. Keep quoted names and flags unchanged.
- Drive `media-box` through `"$MB" video-compress ...` and `image-convert` through `"$IC" ...`. There is no wrapper script.
- Redirect stdout and stderr into files under `artifacts/verify-media-box/<feature-id>/`. Record `exit=$?` in `exit.txt` immediately after the command.
- Resolve `media-box` outputs with a glob plus `ls -t` (`sample-*.mp4`). The `-yymmddHHMMSS` suffix is UTC, not local time.
- Probe produced media with `bash .agents/skills/verify-media-box/helpers/probe-media.sh <file>` and save that output as `*.probe.txt`.
- Inspect image outputs with `ffprobe -v error -select_streams v:0 -show_entries stream=codec_name,width,height -of default=nw=1 <file>`.
- Clean scratch with `bash .agents/skills/verify-media-box/helpers/cleanup.sh <run-id>` after every attempt.

## Proof and skip reporting

- Capture the user action and the resulting state, not only the final screen.
- CLI proof includes the command, stdout, stderr, and exit code.
- Media proof includes an independent probe of the produced file: codec, dimensions, fps, frame count, bytes, and keyframes where relevant.
- Mutation proof includes a read-only second view: the produced files, their names and sizes, and the content of any archived command or sentinel file.
- Record the feature ID and entry point used with every artifact. The artifact directory is named after the feature, and each entry point keeps one file.
- Report an unreachable path with the attempted command and the unmet precondition.
- Do not report a skipped entry point as verified through a different path.

## Feature entry contract

Each feature file starts with an H1 title and one paragraph describing the user-visible behavior. It then uses exactly four H2 sections in this order.

1. `Sub-features` lists short IDs with one line for each behavior.
2. `How to get to it (user POV)` lists every user entry point.
3. `Driving it with bash CLI` starts with `Preconditions:` and uses labeled bullets that pair each user action with an exact command and observable result.
4. `Gotchas` lists traps that can waste or invalidate a verification run.

Keep implementation details out of the map. Name only user paths, stable handles, required state, commands, and observable proof.

## Features

- [video-compress](./video-compress.md) covers single-file compression with defaults, output naming and location, explicit output directory, AV1 output proof, empty input, and invalid arguments.
- [video-compress-options](./video-compress-options.md) covers resolution, fps, and GOP tuning, verbose report content, command archival, and existing archive file behavior.
- [batch-scan](./batch-scan.md) covers directory scanning with `-d`, repeated `-i` dedupe, mixed success and failure batches, and empty input.
- [image-convert](./image-convert.md) covers dry-run planning, recursive conversion with mirrored output, skip and overwrite, same-batch name collisions, and missing `-f`.
- [image-convert-options](./image-convert-options.md) covers `--list-formats`, JPEG `-q` effect, `--meta list`, and invalid quality rejection.
