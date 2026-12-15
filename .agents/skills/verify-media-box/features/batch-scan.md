# Batch scanning and mixed results

Passing a directory to `-i` scans it for videos using the extension whitelist; `-d` controls recursion depth, repeated `-i` inputs are merged and deduplicated, one bad file fails only itself while the rest of the batch continues, and a path with no videos is a hard error.

## Sub-features

- `batch-depth` `-d 0` (default) processes only files directly inside the directory; `-d 1` adds immediate subdirectories; non-video extensions are ignored.
- `batch-multi-input-dedupe` repeating `-i` for the same video (even via a different path spelling) processes it once.
- `batch-partial-failure` a corrupt `.mp4` is reported as failed at the `读取元数据` stage while other files still succeed; the process exits 0.
- `batch-empty` a directory with no videos exits 1 with a not-found error on stderr.

## How to get to it (user POV)

- Run `media-box video-compress -i <dir> -o <out-dir>` (depth 0) or add `-d 1` to include subdirectories.
- Repeat `-i <video> -i <video>` to pass several inputs.
- Point `-i` at a directory containing a broken video alongside good ones.
- Point `-i` at an empty directory.

## Driving it with bash CLI

Preconditions:

- `bash .agents/skills/verify-media-box/helpers/doctor.sh` exits 0 with `RESULT: healthy`.
- Commands run from the repo root; `MB="$HOME/.cache/media-box-target/debug/media-box.exe"`.
- Scratch run id `batch-scan`; evidence goes to `artifacts/verify-media-box/batch-scan/`.

- **Build a mixed fixture tree.** Run:
  ```bash
  S=".verify-scratch/batch-scan"; A="artifacts/verify-media-box/batch-scan"
  bash .agents/skills/verify-media-box/helpers/cleanup.sh batch-scan
  mkdir -p "$S/tree/top/nested" "$S/tree/empty" "$A"
  bash .agents/skills/verify-media-box/helpers/make-fixture.sh "$S/tree/top/one.mp4"
  cp "$S/tree/top/one.mp4" "$S/tree/top/nested/two.mp4"
  printf 'not a video\n' > "$S/tree/top/notes.txt"
  : > "$S/tree/top/broken.mp4"
  ```
  `top/` contains `one.mp4`, `notes.txt`, `broken.mp4`; `top/nested/` contains `two.mp4`; `empty/` is empty.
- **Default depth 0.** Run:
  ```bash
  S=".verify-scratch/batch-scan"; A="artifacts/verify-media-box/batch-scan"; MB="$HOME/.cache/media-box-target/debug/media-box.exe"
  "$MB" video-compress -i "$S/tree/top" -o "$S/out-d0" -p 10 > "$A/depth0.stdout.txt" 2> "$A/depth0.stderr.txt"; echo "exit=$?" > "$A/depth0.exit.txt"
  find "$S/out-d0" -type f | sort > "$A/depth0.files.txt"
  ```
  `exit.txt` reads `exit=0`; stderr is empty; stdout contains `成功 1 · 失败 1 · 未处理 0`, a `=== 失败 ===` section with `broken.mp4` and `失败于 读取元数据`, and no `two.mp4`; `depth0.files.txt` lists exactly one `one-<timestamp>.mp4`.
- **Depth 1 includes the nested clip.** Run:
  ```bash
  S=".verify-scratch/batch-scan"; A="artifacts/verify-media-box/batch-scan"; MB="$HOME/.cache/media-box-target/debug/media-box.exe"
  "$MB" video-compress -i "$S/tree/top" -d 1 -o "$S/out-d1" -p 10 > "$A/depth1.stdout.txt" 2> "$A/depth1.stderr.txt"; echo "exit=$?" > "$A/depth1.exit.txt"
  find "$S/out-d1" -type f | sort > "$A/depth1.files.txt"
  ```
  `exit.txt` reads `exit=0`; stdout contains `成功 2 · 失败 1 · 未处理 0`; `depth1.files.txt` lists exactly one `one-<timestamp>.mp4` and one `two-<timestamp>.mp4`; neither `notes.txt` nor `broken.mp4` has an output file.
- **Repeated input is deduplicated.** Run:
  ```bash
  S=".verify-scratch/batch-scan"; A="artifacts/verify-media-box/batch-scan"; MB="$HOME/.cache/media-box-target/debug/media-box.exe"
  "$MB" video-compress -i "$S/tree/top/one.mp4" -i "$S/tree/top/one.mp4" -o "$S/out-dup" -p 10 > "$A/dedupe.stdout.txt" 2> "$A/dedupe.stderr.txt"; echo "exit=$?" > "$A/dedupe.exit.txt"
  find "$S/out-dup" -type f | sort > "$A/dedupe.files.txt"
  ```
  `exit.txt` reads `exit=0`; stdout contains `成功 1 · 失败 0 · 未处理 0` and only one `✓` entry; `dedupe.files.txt` lists exactly one `.mp4`.
- **Empty directory is a hard error.** Run:
  ```bash
  S=".verify-scratch/batch-scan"; A="artifacts/verify-media-box/batch-scan"; MB="$HOME/.cache/media-box-target/debug/media-box.exe"
  "$MB" video-compress -i "$S/tree/empty" > "$A/empty.stdout.txt" 2> "$A/empty.stderr.txt"; echo "exit=$?" > "$A/empty.exit.txt"
  ```
  `exit.txt` reads `exit=1`; stdout is empty; stderr contains `在输入路径中未找到视频文件` and the empty directory path.
- **Proof artifacts.** Under `artifacts/verify-media-box/batch-scan/`: `depth0.{stdout,stderr,exit}.txt`, `depth0.files.txt`, `depth1.*`, `dedupe.*`, `empty.*`.

## Gotchas

- Batch exit code is 0 even when individual files fail; failures appear only in the `=== 失败 ===` section and the summary counts. Never treat exit 0 as "all succeeded".
- `-d` is the maximum recursion depth under each input directory (`-d 0` = that directory only, `-d 1` = plus immediate subdirectories; upper bound 255).
- Output files from an earlier run are themselves videos. If you pass a directory to `-i` without `-o`, prior outputs in that directory are picked up as new inputs; always use dedicated `-o` directories for counting proofs.
- A zero-byte `.mp4` is deliberately used to exercise the failure path; if you rerun expecting clean results, rebuild the scratch tree (or remove it) first.
- Non-video files (`notes.txt`) are skipped silently and are not counted in totals or as failures.
- Paths and lines in piped stdout may be truncated with `…`; rely on summary substrings, `find` listings, and probes.
- Give each entry point its own `-o` directory (`out-d0`, `out-d1`, `out-dup`); timestamped names prevent overwrites within one directory but would confuse file-count assertions.
