# VMAF 两口径

> 代码：`crates/media-box-core/src/vmaf.rs`（滤镜图）、`crf_probe.rs`(测量)。
> 索引见 [AGENTS.md](../../AGENTS.md)。搜索策略见 [crf-search.md](crf-search.md)。

`vmaf.rs` 按 `VmafMeasureMode` 构造 libvmaf 滤镜图。同规格的参考支路直接复用 `settings.video_filter()`，与样本编码走完全相同的滤镜链，只衡量编码损失；全规格把失真帧放大回源分辨率，衡量编码 + 降规格的总损失，只在搜索完成后测一次做告警。

**两路都不重采样，只对齐时间轴起点**（`setpts=PTS-STARTPTS`）。帧的对应关系由**样本编码的 `-fps_mode passthrough`** 保证：样本帧携带源片原始时间戳，libvmaf 的 framesync 按时间戳配对，失真帧必然对上它所来自的那一源帧。

不要在滤镜图里加 `fps` 或 `setpts=N/FRAME_RATE/TB`，两者都会引入错帧且**不会报错**：

| 写法 | 后果 | 实测 |
|---|---|---|
| 两路加 `fps` | 各按自己时间戳重采样，选到的不是同一批帧 | VFR 同规格 98.65 → 95.36 |
| 降帧时失真路加 `fps=源帧率` | 复制出的帧被拿去对比相邻源帧 | 全规格 89.14 → 57.42 |
| `setpts=N/FRAME_RATE/TB` | 非恒定帧率链路取不到 `FRAME_RATE`，静默算错 | VFR 同规格 98.65 → 69.33 |

<!-- guard: crates/media-box-core/src/vmaf.rs::full_spec_never_resamples_even_when_the_frame_rate_was_reduced -->
<!-- guard: crates/media-box-core/src/vmaf.rs::neither_path_resamples_timestamps -->
<!-- guard: crates/media-box-core/src/vmaf.rs::the_two_modes_measure_different_resolutions -->
上表三行都有反向断言：加一个 `fps` 过滤器，测试立刻红。

样本编码默认是 CFR（ffmpeg 会把 VFR 源重采样成 CFR），那样样本时间戳与原始参考路对不上，VFR 源上全规格会掉到 32.35。加 `-fps_mode passthrough` 后恢复为 90.20。滤镜链里的 `fps=` 会自行定出恒定帧率，不受影响。`output_resolution()` 按 ffmpeg `scale` 语义反算实际尺寸（coded AR 取更紧的一维、`force_divisible_by=2` 取最近偶数），原先直接取目标边界会在 DCI 4K→720p、横屏→竖屏目标等场景选错 CRF 区间和模型。`-r` 的两个值按「主维度x次维度」解释：目标框先按源朝向旋转（`ResolutionDownScaling::oriented_target`，竖屏源 + 横屏目标 → 框转为高x宽；正方形源不交换），再做框内等比缩小——否则跨朝向会把画面缩得过小（如竖屏 2K 配 720p 会得到 406x720）。`probe.rs` 读 `sample_aspect_ratio` 与显示矩阵：90°/270° 旋转按 ffmpeg 解码后的显示朝向交换宽高并反转 SAR；显示矩阵优先于旧式 `TAG:rotate` 标签。ffprobe 报的是 coded 尺寸，不换算会让全规格的 scale 目标横竖颠倒。

模型按被测口径的分辨率各自选择：4K 用 `vmaf_v1.0.16_1d5h_2160`，其余用 `vmaf_v1.0.16_3d0h`。两口径分数不在同一观看条件尺度，**不做跨口径标定**。

`SampleMeasurer::full_spec_is_distinct` 现在只决定要不要发全规格告警（未降规格时两口径等价，无需再测）。

VMAF 测量意图是**颗粒合成后的最终观感**：`crf_probe.rs` 的 `build_vmaf_command` 两路都不加 `-export_side_data +film_grain`，让失真帧与源片按各自码流正常合成颗粒。该选项是 per-input 的，单侧设置会造成两路颗粒口径不一致。
