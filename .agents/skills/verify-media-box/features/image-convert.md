# Image convert (batch conversion)

`image-convert` converts images between png, jpg, jpeg, gif, webp, and bmp. It plans a batch with `--dry-run` and mirrors the source directory tree under `-o`. Existing outputs are skipped unless `--overwrite` is set. Same-batch name collisions get numeric suffixes. A conversion that omits `-f` is rejected.

## Sub-features

- `ic-dry-run` `--dry-run` prints one `计划` line per file and the `计划 N` summary without writing any file.
- `ic-convert-mirror` `-i <dir> -d 1 -f webp -o <out>` converts matching images, mirrors nested directories under the output dir, and reports per-file `成功` plus totals.
- `ic-output-valid` each converted file decodes with the target codec and keeps the source width and height.
- `ic-skip-existing` existing output files are reported as `跳过` and left untouched, exit code stays 0.
- `ic-overwrite` `--overwrite` reconverts over existing outputs (`成功` instead of `跳过`).
- `ic-collision-suffix` two sources with the same basename in one batch produce `photo.png` and `photo-1.png` without overwriting.
- `ic-missing-format` running without `-f` exits 1 with a missing-format error and writes nothing.

## How to get to it (user POV)

- Run `image-convert -i <dir> -f <format> -o <out> [--dry-run] [--overwrite] [-d <depth>]`.
- Run `image-convert -i <file-a> -i <file-b> -f <format> -o <out>` where both inputs share a basename.
- Run `image-convert -i <dir>` without `-f` to hit validation.

## Driving it with bash CLI

Preconditions:

- `bash .agents/skills/verify-media-box/helpers/doctor.sh` exits 0 with `RESULT: healthy`.
- Commands run from the repo root; `IC="$HOME/.cache/media-box-target/debug/image-convert.exe"`.
- Scratch run id `image-convert`; evidence goes to `artifacts/verify-media-box/image-convert/`.
- Repo fixtures under `crates/image-convert/tests/fixtures/` are copied into scratch, never modified (`photo_mountain.png` is 1021x1280; `photo_desert.jpg` is 1280x844; `photo_rock.jpg` is 1280x976; `photo_nebula.jpg` is 1280x1032).

- **Prepare the source tree from a clean scratch.** Run:
  ```bash
  S=".verify-scratch/image-convert"; A="artifacts/verify-media-box/image-convert"
  bash .agents/skills/verify-media-box/helpers/cleanup.sh image-convert
  mkdir -p "$S/src/sub" "$S/out" "$A"
  cp crates/image-convert/tests/fixtures/photo_mountain.png "$S/src/"
  cp crates/image-convert/tests/fixtures/photo_desert.jpg "$S/src/sub/"
  ```
  `src/` holds `photo_mountain.png`; `src/sub/` holds `photo_desert.jpg`; `out/` is empty.
- **Dry run plans without writing.** Run:
  ```bash
  S=".verify-scratch/image-convert"; A="artifacts/verify-media-box/image-convert"; IC="$HOME/.cache/media-box-target/debug/image-convert.exe"
  "$IC" -i "$S/src" -d 1 -f webp -o "$S/out" --dry-run > "$A/dry-run.stdout.txt" 2> "$A/dry-run.stderr.txt"; echo "exit=$?" > "$A/dry-run.exit.txt"
  find "$S/out" -type f | sort > "$A/dry-run.out-files.txt"
  ```
  `exit.txt` reads `exit=0`; stderr is empty; stdout has two lines starting with `计划 ` naming `photo_mountain.png` and `photo_desert.jpg`, and the summary `总计 2 个：成功 0，跳过 0，失败 0，计划 2，输出 0 字节`; `dry-run.out-files.txt` is empty.
- **Convert recursively with mirrored output.** Run:
  ```bash
  S=".verify-scratch/image-convert"; A="artifacts/verify-media-box/image-convert"; IC="$HOME/.cache/media-box-target/debug/image-convert.exe"
  "$IC" -i "$S/src" -d 1 -f webp -o "$S/out" > "$A/convert.stdout.txt" 2> "$A/convert.stderr.txt"; echo "exit=$?" > "$A/convert.exit.txt"
  find "$S/out" -type f | sort > "$A/convert.out-files.txt"
  { echo "== photo_mountain.webp =="; ffprobe -v error -select_streams v:0 -show_entries stream=codec_name,width,height -of default=nw=1 "$S/out/photo_mountain.webp"; echo "== sub/photo_desert.webp =="; ffprobe -v error -select_streams v:0 -show_entries stream=codec_name,width,height -of default=nw=1 "$S/out/sub/photo_desert.webp"; } > "$A/convert.probe.txt"
  ```
  `exit.txt` reads `exit=0`; stdout contains `总计 2 个：成功 2，跳过 0，失败 0，计划 0`; `convert.out-files.txt` lists `out/photo_mountain.webp` and `out/sub/photo_desert.webp`; `convert.probe.txt` shows `codec_name=webp`, `width=1021`/`height=1280` for the first and `codec_name=webp`, `width=1280`/`height=844` for the second.
- **Rerun skips existing outputs.** Run the same conversion again:
  ```bash
  S=".verify-scratch/image-convert"; A="artifacts/verify-media-box/image-convert"; IC="$HOME/.cache/media-box-target/debug/image-convert.exe"
  "$IC" -i "$S/src" -d 1 -f webp -o "$S/out" > "$A/skip.stdout.txt" 2> "$A/skip.stderr.txt"; echo "exit=$?" > "$A/skip.exit.txt"
  ```
  `exit.txt` reads `exit=0`; stdout contains `跳过` and `总计 2 个：成功 0，跳过 2，失败 0，计划 0，输出 0 字节`; both output files remain in place unchanged.
- **Overwrite reconverts.** Run with `--overwrite`:
  ```bash
  S=".verify-scratch/image-convert"; A="artifacts/verify-media-box/image-convert"; IC="$HOME/.cache/media-box-target/debug/image-convert.exe"
  "$IC" -i "$S/src" -d 1 -f webp -o "$S/out" --overwrite > "$A/overwrite.stdout.txt" 2> "$A/overwrite.stderr.txt"; echo "exit=$?" > "$A/overwrite.exit.txt"
  ```
  `exit.txt` reads `exit=0`; stdout contains `总计 2 个：成功 2，跳过 0，失败 0，计划 0`; both outputs remain valid.
- **Same-batch basename collision.** Run:
  ```bash
  S=".verify-scratch/image-convert"; A="artifacts/verify-media-box/image-convert"; IC="$HOME/.cache/media-box-target/debug/image-convert.exe"
  mkdir -p "$S/collide/a" "$S/collide/b"
  cp crates/image-convert/tests/fixtures/photo_rock.jpg "$S/collide/a/photo.jpg"
  cp crates/image-convert/tests/fixtures/photo_nebula.jpg "$S/collide/b/photo.jpg"
  "$IC" -i "$S/collide/a/photo.jpg" -i "$S/collide/b/photo.jpg" -f png -o "$S/out-collide" > "$A/collision.stdout.txt" 2> "$A/collision.stderr.txt"; echo "exit=$?" > "$A/collision.exit.txt"
  find "$S/out-collide" -type f | sort > "$A/collision.out-files.txt"
  { for f in "$S"/out-collide/*.png; do echo "== $(basename "$f") =="; ffprobe -v error -select_streams v:0 -show_entries stream=codec_name,width,height -of default=nw=1 "$f"; done; } > "$A/collision.probe.txt"
  ```
  `exit.txt` reads `exit=0`; stdout contains `总计 2 个：成功 2，跳过 0，失败 0，计划 0`; `collision.out-files.txt` lists exactly `out-collide/photo-1.png` and `out-collide/photo.png`; `collision.probe.txt` shows both as `codec_name=png` with sizes (1280x1032 for `photo-1.png`, 1280x976 for `photo.png`).
- **Missing target format.** Run:
  ```bash
  S=".verify-scratch/image-convert"; A="artifacts/verify-media-box/image-convert"; IC="$HOME/.cache/media-box-target/debug/image-convert.exe"
  "$IC" -i "$S/src" > "$A/missing-format.stdout.txt" 2> "$A/missing-format.stderr.txt"; echo "exit=$?" > "$A/missing-format.exit.txt"
  find "$S/src" -type f | sort > "$A/missing-format.src-files.txt"
  ```
  `exit.txt` reads `exit=1`; stdout is empty; stderr contains `缺少目标格式：用 -f 指定输出格式`; `missing-format.src-files.txt` lists only the two original fixture files (no new files written beside sources).
- **Proof artifacts.** Under `artifacts/verify-media-box/image-convert/`: `dry-run.*`, `convert.*`, `skip.*`, `overwrite.*`, `collision.*`, `missing-format.*` (`stdout.txt`, `stderr.txt`, `exit.txt`, plus the probe/listing files above).

## Gotchas

- `-d` defaults to 0: `-i <dir>` without `-d 1` ignores `sub/`; the expected total becomes 1 instead of 2.
- Without `-o`, outputs are written beside each source; with `-o`, the source-relative directory tree is mirrored under the output directory (`sub/photo_desert.webp`).
- Per-file report lines are truncated at 120 display columns with `…` when stdout is a pipe, which can cut the target filename tail. Assert the summary counts, `find` listings, and ffprobe facts rather than path tails.
- Existing outputs are skipped with exit code 0; exit code alone cannot prove a conversion. Assert `成功 N`/`跳过 N` totals and that the output files exist and probe correctly.
- `--overwrite` only affects files that already exist; without it, rerunning the same command produces `跳过`.
- Collision suffixes (`-1`, `-2`, ...) are assigned within a single batch in source order; across separate runs an existing `photo.png` is skipped unless `--overwrite`, so reruns do not create new suffixes.
- `--dry-run` must leave the output directory empty; verify with `find "$S/out" -type f`.
- `-f` accepts `png`, `jpg`, `jpeg`, `gif`, `webp`, `bmp`; an unknown format is rejected by the CLI before any file is read.
- Source discovery is by extension; unsupported files placed in the input tree are silently ignored and not counted.
