# 编码参数、GOP 与命令组装

> 代码：`encoder.rs`（参数与 `-vf`）、`ffmpeg_args.rs`（命令构建器）、`encode_job.rs`（正式编码）。
> 索引见 [AGENTS.md](../../AGENTS.md)。

## 编码参数

`libsvtav1`，`-preset <p>`，`-crf <crf>`，`yuv420p10le`；音频 `-c:a copy`；缩放与限帧通过 `scale=...:flags=lanczos` 和 `fps=` 滤镜完成。滤镜顺序：先 `fps` 再 `scale`，链更短、缩放输入更少。

## 关键帧策略

关键帧策略由 `--gop`（`encoder::GopMode`，默认 `archive`）决定，样本编码与正式编码必须同口径（都走 `Av1EncodeArgs::with_gop`）：

| 模式 | 命令差异 | 语义 |
|---|---|---|
| `archive` | `-flags -cgop` + `svtav1-params` 带 `keyint=-1` | 无限 GOP + open GOP，仅切镜处插 I 帧 |
| `edit` / `stream` | `-g <round(间隔秒 × 输出帧率)>`，不传 `-flags`（保留 ffmpeg 默认 `+cgop` → closed GOP），`svtav1-params` **不带 keyint** | 周期关键帧（间隔 1 秒 / 2 秒，秒数只体现在 help 文案里）；`gop` 单位是帧，`-g N` 映射为 `intra_period_length = N-1` |
| `vod` | 既不传 `-g` 也不带 keyint | 沿用 SVT-AV1 库默认 `--keyint -2`（约 5 秒上限）+ closed GOP |

不变量：`svtav1-params` 在 ffmpeg 侧于 avctx 参数之后解析、最后生效，写 `keyint` 会覆盖 `-g`，所以周期/自动模式绝不能在 params 里带 keyint；`archive` 依赖 `-flags -cgop` 关闭 closed GOP，非 archive 模式则依赖 ffmpeg libsvtav1 的默认 `flags +cgop`（`intra_refresh_type=2`）。

<!-- guard: crates/media-box-core/src/encoder.rs::archive_mode_keeps_infinite_gop_and_open_flags -->
<!-- guard: crates/media-box-core/src/encoder.rs::periodic_modes_set_g_in_frames_and_closed_gop -->
<!-- guard: crates/media-box-core/src/encoder.rs::vod_mode_relies_on_svt_av1_auto_keyint -->
<!-- guard: crates/media-box-core/src/encoder.rs::target_box_orientation_follows_the_source -->

## 命令组装

ffmpeg 命令统一由 `ffmpeg_args::FfmpegCommand` 组装：方法调用顺序即参数顺序（`-ss` 在 `-i` 前后语义不同，构建器刻意不重排），覆盖 VMAF 测量、样本编码、scdet、YDIF 探测与正式编码五路。ffprobe 是不同工具、仅一处调用，不纳入该构建器。所有命令组装都是纯函数，用 `get_args()` 完整序列断言锁定参数顺序，不启动 ffmpeg。`process::display_command` 对含空白的参数加引号，保证展示的命令可直接重放。
