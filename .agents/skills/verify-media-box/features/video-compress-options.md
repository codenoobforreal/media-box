# Video compress options

Tuning flags change the encoded product: `-r` caps output resolution, `-f` caps frame rate, `-g` selects the keyframe strategy, `--verbose` adds stage timings, the CRF basis, and the full ffmpeg command to the summary, and `--commands-file` archives every ffmpeg command.

## Sub-features

- `opt-downscale-fps` `-r 160x120 -f 12` produces a 160x120, 12 fps AV1 file and prints a full-spec VMAF warning when downscaling loses quality against the target.
- `opt-gop-edit` `-g edit` places a keyframe every second of output (at 12 fps: keyframes at 0 s and 1 s).
- `opt-verbose-report` `--verbose` adds a `耗时` stage-timing line and the complete `ffmpeg` command line to the summary.
- `opt-commands-file` `--commands-file PATH` writes a `# <source>` comment plus the complete ffmpeg command for each file.
- `opt-commands-file-exists` an existing archive path is never overwritten; compression still succeeds and a warning is printed.

## How to get to it (user POV)

- Run `media-box video-compress -i <video> -o <dir> -r 160x120 -f 12 -g edit`.
- Run `media-box video-compress -i <video> -o <dir> --verbose`.
- Run `media-box video-compress -i <video> -o <dir> --commands-file <path>`, both with a fresh path and with an existing file.
- Choose GOP mode with `-g archive|edit|stream|vod`.

## Driving it with bash CLI

Preconditions:

- `bash .agents/skills/verify-media-box/helpers/doctor.sh` exits 0 with `RESULT: healthy`.
- Commands run from the repo root; `MB="$HOME/.cache/media-box-target/debug/media-box.exe"`.
- Scratch run id `video-compress-options`; evidence goes to `artifacts/verify-media-box/video-compress-options/`.

- **Prepare fixture.** Run:
  ```bash
  S=".verify-scratch/video-compress-options"; A="artifacts/verify-media-box/video-compress-options"
  bash .agents/skills/verify-media-box/helpers/cleanup.sh video-compress-options
  mkdir -p "$S/in" "$A"
  bash .agents/skills/verify-media-box/helpers/make-fixture.sh "$S/in/sample.mp4"
  ```
  `.verify-scratch/video-compress-options/in/sample.mp4` exists (2 s, 320x240, 24 fps, 48 frames).
- **Downscale, cap fps, edit-friendly GOP.** Run:
  ```bash
  S=".verify-scratch/video-compress-options"; A="artifacts/verify-media-box/video-compress-options"; MB="$HOME/.cache/media-box-target/debug/media-box.exe"
  "$MB" video-compress -i "$S/in/sample.mp4" -o "$S/out" -r 160x120 -f 12 -g edit -p 10 > "$A/options.stdout.txt" 2> "$A/options.stderr.txt"; echo "exit=$?" > "$A/options.exit.txt"
  OUT=$(ls -t "$S"/out/sample-*.mp4 | head -1)
  bash .agents/skills/verify-media-box/helpers/probe-media.sh "$OUT" > "$A/options.probe.txt"
  ```
  `exit.txt` reads `exit=0`; stderr is empty; stdout contains `成功 1 · 失败 0`, `分辨率 320x240 → 160x120`, `帧率 24 → 12`, and a warning line containing `全规格 VMAF` and `< 目标 91`. `options.probe.txt` contains `codec_name=av1`, `width=160`, `height=120`, `r_frame_rate=12/1`, `nb_frames=24`, and `keyframes: 0.000000 1.000000`.
- **Verbose report and command archive.** Run:
  ```bash
  S=".verify-scratch/video-compress-options"; A="artifacts/verify-media-box/video-compress-options"; MB="$HOME/.cache/media-box-target/debug/media-box.exe"
  "$MB" video-compress -i "$S/in/sample.mp4" -o "$S/out-verbose" --verbose --commands-file "$S/commands.txt" -p 10 --gop stream > "$A/verbose.stdout.txt" 2> "$A/verbose.stderr.txt"; echo "exit=$?" > "$A/verbose.exit.txt"
  cp "$S/commands.txt" "$A/verbose.commands.txt"
  ```
  `exit.txt` reads `exit=0`; stderr is empty; stdout contains `成功 1 · 失败 0`, `关键帧 2 秒`, `CRF`, a `耗时` line containing `读取元数据`, `CRF 搜索`, `正式编码`, and an `ffmpeg ` command containing `-c:v libsvtav1`, `-crf`, and `-g 48`. `verbose.commands.txt` has a `# ` source-path line and one `ffmpeg ` line containing `-c:v libsvtav1` and `-g 48`.
- **Existing archive path is kept.** Run:
  ```bash
  S=".verify-scratch/video-compress-options"; A="artifacts/verify-media-box/video-compress-options"; MB="$HOME/.cache/media-box-target/debug/media-box.exe"
  echo SENTINEL > "$S/sentinel.txt"
  "$MB" video-compress -i "$S/in/sample.mp4" -o "$S/out-sentinel" -p 10 --commands-file "$S/sentinel.txt" > "$A/sentinel.stdout.txt" 2> "$A/sentinel.stderr.txt"; echo "exit=$?" > "$A/sentinel.exit.txt"
  cp "$S/sentinel.txt" "$A/sentinel.commands.txt"
  ```
  `exit.txt` reads `exit=0`; stdout still contains `成功 1 · 失败 0` and a warning containing `命令归档写入失败`; `sentinel.commands.txt` contains exactly `SENTINEL` (no ffmpeg line); one `sample-*.mp4` exists in `$S/out-sentinel`.
- **Proof artifacts.** Under `artifacts/verify-media-box/video-compress-options/`: `options.{stdout,stderr,exit}.txt`, `options.probe.txt`, `verbose.{stdout,stderr,exit}.txt`, `verbose.commands.txt`, `sentinel.{stdout,stderr,exit}.txt`, `sentinel.commands.txt`.

## Gotchas

- The `全规格 VMAF ... < 目标 91` warning is an expected informational result of explicitly downscaling, not an encoding failure; the job is still `成功 1 · 失败 0` and exits 0.
- In non-TTY runs the interactive dashboard (live progress, per-round CRF table) is not rendered; only the plain-text summary exists. Verbose proof must assert summary lines (`参数`, `耗时`, `命令`), not dashboard output.
- When the single-line ffmpeg command exceeds terminal width, `--verbose` prints it twice (single line plus a per-argument list labeled `命令（逐参数，展示用；复制请用上方单行）`). Assert command content, not line counts.
- `-f` is the frame-rate cap; `-g` is the GOP mode. Do not confuse them with `image-convert`'s `-f` (format).
- With `-g stream` the keyframe interval is 2 s of output: 24 fps gives `-g 48`. With `-g edit` at 12 fps the keyframes land at 0 s and 1 s.
- `--commands-file` refuses to overwrite an existing file (warning text goes to stdout, exit stays 0). Use a fresh path per run when you need the archive.
- The archive and output filenames contain UTC timestamps; resolve files with `ls -t` and the documented globs instead of fixed names.
