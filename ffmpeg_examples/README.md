# ffmpeg_examples

本目录保存解析代码依赖的外部输出样本与字段说明。这些文件供 Agent 核对文本契约，不是给用户看的教程。解析逻辑一旦改动，先对照这里的样本确认字段名、顺序与格式没有变化。

## 文件与对应代码

| 文件 | 内容 | 对应代码 |
|---|---|---|
| `progress pipe example.txt` | `ffmpeg -progress pipe:1` 的原始输出，包含 `out_time_ms`、`total_size`、`progress` 等键 | `media-box-core/src/progress.rs`：`FfmpegProgressLineParser` |
| `ffprobe params explain.md` | ffprobe 流与格式各字段的含义 | `media-box-core/src/probe.rs`：`ProbeRaw::absorb` 读取的字段 |
| `metadata.jsonc` | `ffprobe ... -of json` 的完整输出样本 | 字段名与 `ffprobe params explain.md` 对照 |
| `scdet sample.txt` | `ffmpeg -vf scdet` 的完整输出样本 | 无 |

## 注意

- 样本是某个历史素材的快照，字段顺序可能与实际输出不同。解析逻辑按键名匹配，不按行序匹配，不要因为样本顺序变化而改代码。
- 修改 `progress.rs` 的键名或 `probe.rs` 的字段集合时，同步更新本目录说明与对应样本。
