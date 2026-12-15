# Video compress (single file)

`media-box video-compress` compresses one video to AV1 using a VMAF-targeted CRF search. It writes a timestamped `.mp4` and prints a plain-text summary when stdout is not a terminal. The feature also defines what happens for empty inputs and invalid arguments.

## Sub-features

- `vc-default-location` compresses a single file with defaults (target VMAF 91, preset 4, archive GOP) and writes the output next to the source.
- `vc-output-name` names the product `<stem>-<yymmddHHMMSS>.mp4` with a UTC timestamp.
- `vc-explicit-output` `-o DIR` creates the directory on demand and writes the product there.
- `vc-av1-output` the product probes as AV1 with the source dimensions and frame rate.
- `vc-empty-input` an input path with no videos exits 1 with a not-found error on stderr.
- `vc-invalid-args` out-of-range values (`-v 200`) are rejected by the CLI with exit 2 before any file is read.

## How to get to it (user POV)

- Run `media-box video-compress -i <video>` in a terminal.
- Run `media-box video-compress -i <video> -o <dir> [-p <preset>] [--commands-file <path>]`.
- Run `media-box video-compress -i <dir-without-videos>` to hit the empty-input error.
- Run `media-box video-compress -i <video> -v 200` to hit argument validation.

## Driving it with bash CLI

Preconditions:

- `bash .agents/skills/verify-media-box/helpers/doctor.sh` exits 0 with `RESULT: healthy`.
- Commands run from the repo root; `MB="$HOME/.cache/media-box-target/debug/media-box.exe"`.
- Scratch run id `video-compress`; evidence goes to `artifacts/verify-media-box/video-compress/`.

- **Prepare fixture.** Create a 2 s clip and directories. Run:
  ```bash
  S=".verify-scratch/video-compress"; A="artifacts/verify-media-box/video-compress"
  bash .agents/skills/verify-media-box/helpers/cleanup.sh video-compress
  mkdir -p "$S/in" "$S/empty" "$A"
  bash .agents/skills/verify-media-box/helpers/make-fixture.sh "$S/in/sample.mp4"
  ```
  `.verify-scratch/video-compress/in/sample.mp4` exists; `probe-media.sh` on it prints `codec_name=h264`, `width=320`, `height=240`, `r_frame_rate=24/1`.
- **Compress with defaults.** Run:
  ```bash
  S=".verify-scratch/video-compress"; A="artifacts/verify-media-box/video-compress"; MB="$HOME/.cache/media-box-target/debug/media-box.exe"
  "$MB" video-compress -i "$S/in/sample.mp4" > "$A/default.stdout.txt" 2> "$A/default.stderr.txt"; echo "exit=$?" > "$A/default.exit.txt"
  ```
  `exit.txt` reads `exit=0`; stderr is empty; stdout contains `成功 1 · 失败 0 · 未处理 0`, `preset 4`, `VMAF 目标 91.0`, `分辨率 320x240 → 320x240`, and `源时长 00:00:00:02`. A new file `$S/in/sample-<12 digits>.mp4` exists next to the source; `sample.mp4` is unchanged.
- **Probe the product.** Run:
  ```bash
  S=".verify-scratch/video-compress"; A="artifacts/verify-media-box/video-compress"
  OUT=$(ls -t "$S"/in/sample-*.mp4 | head -1)
  bash .agents/skills/verify-media-box/helpers/probe-media.sh "$OUT" > "$A/default.probe.txt"
  cat "$A/default.probe.txt"
  ```
  Probe output contains `codec_name=av1`, `width=320`, `height=240`, `r_frame_rate=24/1`, `nb_frames=48`, `bytes:` greater than 0, and a `keyframes:` line starting with `0.000000`.
- **Explicit output directory and command archive.** Run:
  ```bash
  S=".verify-scratch/video-compress"; A="artifacts/verify-media-box/video-compress"; MB="$HOME/.cache/media-box-target/debug/media-box.exe"
  "$MB" video-compress -i "$S/in/sample.mp4" -o "$S/out" -p 10 --commands-file "$S/commands.txt" > "$A/outdir.stdout.txt" 2> "$A/outdir.stderr.txt"; echo "exit=$?" > "$A/outdir.exit.txt"
  OUT=$(ls -t "$S"/out/sample-*.mp4 | head -1)
  bash .agents/skills/verify-media-box/helpers/probe-media.sh "$OUT" > "$A/outdir.probe.txt"
  cp "$S/commands.txt" "$A/commands.txt"
  ```
  `exit.txt` reads `exit=0`; `$S/out` was created by the run and holds exactly one `sample-*.mp4`; stdout contains `成功 1 · 失败 0` and `preset 10`; `artifacts/verify-media-box/video-compress/commands.txt` contains a `# ` source-path line and an `ffmpeg ` line with `-c:v libsvtav1`; the probe contains `codec_name=av1`.
- **Empty input directory.** Run:
  ```bash
  S=".verify-scratch/video-compress"; A="artifacts/verify-media-box/video-compress"; MB="$HOME/.cache/media-box-target/debug/media-box.exe"
  "$MB" video-compress -i "$S/empty" > "$A/empty-dir.stdout.txt" 2> "$A/empty-dir.stderr.txt"; echo "exit=$?" > "$A/empty-dir.exit.txt"
  ```
  `exit.txt` reads `exit=1`; stdout is empty; stderr contains `在输入路径中未找到视频文件` and the input path; no output file is created.
- **Invalid target VMAF.** Run:
  ```bash
  S=".verify-scratch/video-compress"; A="artifacts/verify-media-box/video-compress"; MB="$HOME/.cache/media-box-target/debug/media-box.exe"
  "$MB" video-compress -i "$S/in/sample.mp4" -v 200 > "$A/bad-args.stdout.txt" 2> "$A/bad-args.stderr.txt"; echo "exit=$?" > "$A/bad-args.exit.txt"
  ```
  `exit.txt` reads `exit=2`; stdout is empty; stderr contains `invalid value '200'` and `必须在 1 到 100 之间`; the count of `sample-*.mp4` files in `$S/in` is unchanged.
- **Proof artifacts.** Everything needed for a proof is under `artifacts/verify-media-box/video-compress/`: `default.stdout.txt`, `default.stderr.txt`, `default.exit.txt`, `default.probe.txt`, `outdir.stdout.txt`, `outdir.stderr.txt`, `outdir.exit.txt`, `outdir.probe.txt`, `commands.txt`, `empty-dir.*`, `bad-args.*`. Confirm they exist after cleanup.

## Gotchas

- The output timestamp `-yymmddHHMMSS` is UTC; local time can differ by hours. Always resolve the product with a glob plus `ls -t`, never a hard-coded name.
- With no `-o`, the product lands in the source directory. A later run that passes that directory to `-i` will collect the previous product as another input video; use single-file `-i` or dedicated `-o` dirs when counting outputs.
- Exit code 0 only means the batch finished: a file that fails mid-pipeline still exits 0 (see `batch-scan`). Empty input exits 1 and clap validation exits 2.
- When stdout is a pipe, summary lines are capped at about 100 columns and end in `…`; parameter tails can be cut off. Assert stable substrings and probe facts, not full-line equality.
- The default preset 4 run is slower than `-p 10`; on the 2 s fixture both finish in a few seconds, so do not add short timeouts.
- `--commands-file` is written in addition to stdout; when the target file already exists the archive fails with a warning (see `video-compress-options`).
