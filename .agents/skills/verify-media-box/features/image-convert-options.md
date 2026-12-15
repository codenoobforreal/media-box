# Image convert options

`image-convert` exposes read-only information modes and encoding knobs: `--list-formats` prints the capability matrix without inputs, `-q` controls JPEG quality, `--meta list` prints a per-image metadata summary without needing a target format, and out-of-range quality values are rejected.

## Sub-features

- `ic-list-formats` `--list-formats` prints png/jpg/gif/webp/bmp with lossy/lossless notes and exits 0 without `-i` or `-f`.
- `ic-jpeg-quality` `-q` changes JPEG output size: lower quality produces a smaller file while keeping dimensions.
- `ic-meta-list` `--meta list` prints one metadata line per image (needs `-i`, not `-f`) and writes no files.
- `ic-invalid-quality` `-q 101` is rejected by the CLI with exit 2 before any conversion.

## How to get to it (user POV)

- Run `image-convert --list-formats`.
- Run `image-convert -i <image.jpg> -f jpg -q 30 -o <dir>` and compare with `-q 85`.
- Run `image-convert -i <dir> -d 1 --meta list`.
- Run `image-convert -i <image.jpg> -f jpg -q 101` to hit validation.

## Driving it with bash CLI

Preconditions:

- `bash .agents/skills/verify-media-box/helpers/doctor.sh` exits 0 with `RESULT: healthy`.
- Commands run from the repo root; `IC="$HOME/.cache/media-box-target/debug/image-convert.exe"`.
- Scratch run id `image-convert-options`; evidence goes to `artifacts/verify-media-box/image-convert-options/`.
- Repo fixtures are copied into scratch, never modified.

- **Prepare scratch and source copies.** Run:
  ```bash
  S=".verify-scratch/image-convert-options"; A="artifacts/verify-media-box/image-convert-options"
  bash .agents/skills/verify-media-box/helpers/cleanup.sh image-convert-options
  mkdir -p "$S/src/sub" "$A"
  cp crates/image-convert/tests/fixtures/photo_mountain.png "$S/src/"
  cp crates/image-convert/tests/fixtures/photo_desert.jpg "$S/src/sub/"
  ```
  `src/photo_mountain.png` and `src/sub/photo_desert.jpg` exist.
- **List formats without inputs.** Run:
  ```bash
  A="artifacts/verify-media-box/image-convert-options"; IC="$HOME/.cache/media-box-target/debug/image-convert.exe"
  "$IC" --list-formats > "$A/list-formats.stdout.txt" 2> "$A/list-formats.stderr.txt"; echo "exit=$?" > "$A/list-formats.exit.txt"
  ```
  `exit.txt` reads `exit=0`; stderr is empty; stdout contains `输出格式` and one line each for `png`, `jpg`, `gif`, `webp`, `bmp`, with `无损` for png/gif/webp/bmp and `有损` for jpg.
- **JPEG quality changes output size.** Run:
  ```bash
  S=".verify-scratch/image-convert-options"; A="artifacts/verify-media-box/image-convert-options"; IC="$HOME/.cache/media-box-target/debug/image-convert.exe"
  mkdir -p "$S/q30" "$S/q85"
  "$IC" -i crates/image-convert/tests/fixtures/photo_desert.jpg -f jpg -q 30 -o "$S/q30" > "$A/q30.stdout.txt" 2> "$A/q30.stderr.txt"; echo "exit=$?" > "$A/q30.exit.txt"
  "$IC" -i crates/image-convert/tests/fixtures/photo_desert.jpg -f jpg -q 85 -o "$S/q85" > "$A/q85.stdout.txt" 2> "$A/q85.stderr.txt"; echo "exit=$?" > "$A/q85.exit.txt"
  wc -c "$S/q30/photo_desert.jpg" "$S/q85/photo_desert.jpg" > "$A/quality-bytes.txt"
  ```
  Both exit files read `exit=0`; both stdouts contain `总计 1 个：成功 1，跳过 0，失败 0`; `quality-bytes.txt` shows the `q30` byte count strictly smaller than the `q85` byte count (observed 121698 vs 370052); both outputs probe as `mjpeg` with `width=1280`, `height=844`.
- **Metadata summary without a target format.** Run:
  ```bash
  S=".verify-scratch/image-convert-options"; A="artifacts/verify-media-box/image-convert-options"; IC="$HOME/.cache/media-box-target/debug/image-convert.exe"
  "$IC" -i "$S/src" -d 1 --meta list > "$A/meta-list.stdout.txt" 2> "$A/meta-list.stderr.txt"; echo "exit=$?" > "$A/meta-list.exit.txt"
  find "$S/src" -type f | sort > "$A/meta-list.src-files.txt"
  ```
  `exit.txt` reads `exit=0`; stderr is empty; stdout has one line for `photo_mountain.png` containing `无 EXIF` and `ICC 3144 字节`, and one line for `photo_desert.jpg` containing `无元数据`; `meta-list.src-files.txt` lists only the two original files (no outputs written).
- **Invalid quality is rejected.** Run:
  ```bash
  S=".verify-scratch/image-convert-options"; A="artifacts/verify-media-box/image-convert-options"; IC="$HOME/.cache/media-box-target/debug/image-convert.exe"
  "$IC" -i crates/image-convert/tests/fixtures/photo_desert.jpg -f jpg -q 101 -o "$S/q-bad" > "$A/bad-quality.stdout.txt" 2> "$A/bad-quality.stderr.txt"; echo "exit=$?" > "$A/bad-quality.exit.txt"
  ```
  `exit.txt` reads `exit=2`; stdout is empty; stderr contains `invalid value '101'` and `必须在 1 到 100 之间`; `$S/q-bad` is not created.
- **Proof artifacts.** Under `artifacts/verify-media-box/image-convert-options/`: `list-formats.*`, `q30.*`, `q85.*`, `quality-bytes.txt`, `meta-list.*`, `bad-quality.*`.

## Gotchas

- `--list-formats` needs neither `-i` nor `-f` and exits before input validation; `--meta list` needs `-i` but not `-f`; normal conversion requires both `-i` and `-f`.
- `-q` only affects JPEG; it is ignored for png/gif/webp/bmp. Compare JPEG sizes only (q30 smaller than q85 on the same source).
- `--meta list` obeys `-d` (default 0 lists only direct children); without `-d 1` the nested `photo_desert.jpg` is not listed.
- Exact metadata text depends on the copied fixture (`photo_mountain.png` reports `无 EXIF，ICC 3144 字节`, `photo_desert.jpg` reports `无元数据`). Do not substitute other images when asserting those strings.
- Piped report lines truncate at 120 display columns with `…`; assert stable substrings and summary counts, not truncated tails.
- Out-of-range `-q` fails in CLI parsing with exit 2 before any output directory is created.
- `--meta list` is read-only: confirm the source tree still contains only the original files.
