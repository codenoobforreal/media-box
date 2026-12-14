# 场景采样与 film-grain

> 代码：`scene_detect.rs`（解析 scdet 日志）、`scene_sampler.rs`（规划与回退）、`ydif_probe.rs`、`ydif_stats.rs`、`film_grain.rs`。
> 索引见 [AGENTS.md](../../AGENTS.md)。CRF 搜索如何消费这些样本见 [crf-search.md](crf-search.md)。

## 场景采样

- `ffmpeg -vf scdet` 全片扫切点；相邻切点间隔 < 1s 视为同一簇，只保留分数最高者。
- 按切点切分场景，丢弃时长 < 2s、与片头/片尾 5% 重叠的场景。
- 取最长的至多 3 个场景，各取中点，单个样本最多 20s。
- 全片 ≤ 100s 时只取全片中点样本（最多 20s）。
- 检测失败、无切点或无可用场景：退化为 1/4、1/2、3/4 位置采样，各最多 20s。

<!-- guard: crates/media-box-core/tests/performance.rs::scene_sampling_bounds_the_search_workload -->
样本数上界由预算测试锁定：采样规划退化会直接放大 CRF 搜索的编码次数。

## film-grain

- 每个样本取约 2s，用 `signalstats` 输出 YDIF，计算均值与变异系数 CV。
- 置信阈值动态计算：`clamp(0.5 + 0.2 × min(ydif / 15, 1), 0.5, 0.7)`。
- 高置信样本数 ≥ `max(1, ceil(K/2))` 时取这些样本的中位数，否则取全部有效样本的中位数。
- YDIF 代表值映射：< 1 → 0，1–3 → 4，3–8 → 8，8–15 → 12，> 15 → 15。
- 分析失败或样本全失效：`film-grain=8`。
