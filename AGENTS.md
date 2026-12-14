# AGENTS.md

面向在本仓库工作的编码 Agent。分工：**用户怎么用看 [README.md](README.md)，代码怎么改看这里。**

本篇只放「每个任务都要知道」的东西：结构、门禁、路由、判断层。算法细节、失败案例与常数取舍在 `docs/agent/`，按路由表打开，不要凭记忆改。

**本文件上限 140 行**（`scripts/check.rs` 的 `docs` 检查强制）：新增一条纪律前先删等量旧行；能变成断言的，不许写成散文。

## 硬门禁

唯一入口 `scripts/gate.sh`，依次跑 fmt / rustfmt / clippy `-D warnings` / 双向 check / test / docs / shapes，报告写到 `$CARGO_TARGET_DIR/agent-gate/last.tsv`。

- 交付贴**报告路径 + 各步退出码**，不贴「已跑」。
- 未跑的步骤保留**原命令**并标 `未运行`，供下个会话执行。
- 本机 `target/` 下的二进制被执行策略拒绝（exit 5）。gate 已把 `CARGO_TARGET_DIR` 指到 `$HOME/.cache/media-box-target`；单独跑 cargo 时自己 export。
- 新克隆后装一次钩子：`git config core.hooksPath .githooks`，否则 `.githooks/pre-push` 不生效。
- 改算法常数、收敛判据、采样或编码参数时，同步更新 `docs/agent/` 对应篇。

## 仓库结构

Cargo workspace，三个成员：

| crate | 类型 | 职责 |
|---|---|---|
| `crates/media-box-core` | 库 | 媒体扫描、输出路径、VMAF 目标搜索、SVT-AV1 编码、终端 UI 等全部逻辑；不依赖 clap，通过入参结构与二进制解耦 |
| `crates/media-box` | 二进制 | `media-box video-compress` 的 CLI 解析与启动 |
| `crates/image-convert` | 二进制 | `image-convert` 的 CLI 与纯 Rust 图片转换引擎 |

两个二进制都依赖 `media-box-core`；`image-convert` 复用 core 的 `collect_files` / `ScannedFile` 与 `OutputNames`。特性开关、依赖清单与「core 不依赖 clap」的边界见 [dependencies.md](docs/agent/dependencies.md)。

## media-box-core 模块地图

| 模块 | 职责 |
|---|---|
| `byte_size` | `ByteSize` 与人类可读体积格式化 |
| `compressor` | 压缩流水线编排：阶段推进、逐文件调度、取消处理（`app` feature） |
| `crf_probe` | CRF 搜索的测量实现（ffmpeg + libvmaf 采样）与搜索日志适配 |
| `crf_search` | CRF 搜索状态机：二分 + 割线混合、收敛（纯逻辑，无外部依赖；同规格单判据） |
| `display_width` | 终端显示宽度估算与截断：CJK 与 emoji 按两列计，不引入 unicode-width |
| `encode_job` | 正式编码的 ffmpeg 命令组装、进度解析与执行 |
| `encoder` | 分辨率/帧率缩减设置、AV1 编码参数与关键帧策略（`GopMode`），拼 `-vf` |
| `ffmpeg_args` | ffmpeg 命令构建器：按调用顺序追加公共选项，纯组装不启动进程（crate 内可见） |
| `film_grain` | film-grain 强度计算：调用 YDIF 探测并汇总代表值 |
| `format` | 时长与 UTC 时间戳格式化 |
| `interrupter` | 取消状态与 Ctrl+C 处理（`install` 属 `app` feature） |
| `media_scan` | 按扩展名递归收集文件（跳过符号链接、去重） |
| `output_path` | 输出基名/最终路径、同批冲突去重 |
| `path_budget` | 文件名长度预算：按 UTF-16 码元截断，截断时附短哈希避免碰撞 |
| `probe` | 用 ffprobe 读元数据（显示分辨率、SAR、旋转、帧率、时长、体积；coded 尺寸换算为显示分辨率） |
| `process` | 子进程输出按行按流读取，带取消轮询 |
| `progress` | 解析 ffmpeg `-progress pipe:1` 输出，算百分比与 ETA |
| `report` | 阶段定义、成功/失败/警告报告模型 |
| `resolution` | 分辨率枚举与解析 |
| `scene_detect` | `ffmpeg scdet` 场景切点检测与日志解析 |
| `scene_sampler` | 由切点规划场景样本（长度、边缘排除、回退） |
| `stats` | 中位数等统计工具 |
| `temp_files` | 进程专属临时目录（`media-box-<pid>`）：CRF 搜索期样本的统一落点 |
| `ui` | 终端仪表盘渲染（`app` feature，依赖 crossterm） |
| `value` | 数值 newtype（CRF、preset、VMAF、帧率、film-grain）及解析 |
| `vmaf` | libvmaf 滤镜图构造（同规格 / 全规格两口径） |
| `ydif_probe` | `signalstats` YDIF 探测 |
| `ydif_stats` | YDIF 序列统计、置信度与强度映射 |

## 路由：改什么先读什么

| 要改的东西 | 先读 | 落点 |
|---|---|---|
| 流水线阶段、终端展示、结束汇总 | [pipeline.md](docs/agent/pipeline.md) | `compressor.rs`、`ui.rs`、`report.rs` |
| 搜索策略、收敛判据、常数 | [crf-search.md](docs/agent/crf-search.md) | `crf_search.rs`、`crf_probe.rs` |
| 场景采样、film-grain | [sampling.md](docs/agent/sampling.md) | `scene_detect.rs`、`scene_sampler.rs`、`ydif_*.rs` |
| VMAF 口径、滤镜、缩放与旋转 | [vmaf.md](docs/agent/vmaf.md) | `vmaf.rs`、`probe.rs`、`resolution.rs` |
| 编码参数、关键帧、命令组装 | [encoding.md](docs/agent/encoding.md) | `encoder.rs`、`ffmpeg_args.rs`、`encode_job.rs` |
| 子进程、进度、取消 | [runtime.md](docs/agent/runtime.md) | `process.rs`、`progress.rs`、`interrupter.rs` |
| 图片格式与批量转换 | [image-convert.md](docs/agent/image-convert.md) | `crates/image-convert/src/` |
| CLI 参数 | `crates/media-box/src/cli.rs` 与 `crates/image-convert/src/cli.rs` 的模块文档 | 与 README 参数表同改（有测试兜底） |
| 测试怎么写、不测什么 | [testing.md](docs/agent/testing.md) | `tests/`、`benches/` |
| 依赖、特性、编译开关 | [dependencies.md](docs/agent/dependencies.md) | `Cargo.toml` |

## 参考数据（ffmpeg_examples/）

存放解析代码所依赖的外部格式样本与说明，供 Agent 核对字段/文本契约，不要随意改动：

- `progress pipe example.txt`：`ffmpeg -progress pipe:1` 的原始输出，对应 `progress.rs` 的解析逻辑。
- `ffprobe params explain.md`：ffprobe 流/格式字段含义，对应 `probe.rs`。
- `metadata.jsonc`：ffprobe JSON 输出样本。
- `scdet example.txt`：`ffmpeg -vf scdet` 的输出样本。

## 注释与文档约定

- 注释面向**理解代码的 Agent**：记录不变量、外部文本契约（ffmpeg/ffprobe 的字段与日志格式）、非显然的取舍和「为什么」。不要复述代码本身就能读出的内容。
- 公共类型、函数、常量尽量有 `///` 文档；模块开头用 `//!` 说明职责与关键约束。
- 常量集中定义并解释其含义与调大的后果，见 `crf_search.rs`。
- 用户可见的文案（CLI 报错、界面提示）是对外契约，改动需有意为之。

## 判断层（不可机器化，靠读）

- **测试的写法与边界**：见 [testing.md](docs/agent/testing.md) 的「原则」「不测什么」；两条不可让渡——断言用户可观察的事实、改实现不该改测试。
- **库与 CLI 解耦**：`media-box-core` 不依赖 clap，新选项先在 core 的入参结构落地，二进制层只做映射。
- **一次交一个窄改动**：参数表、README、测试三处同步算一个改动；「顺手重构」另开一次。
