# AGENTS.md

本文件面向在本仓库中工作的 AI 模型 / 编码 Agent：说明仓库结构、核心算法与不变量、测试约定，方便直接阅读和修改代码。面向最终用户的操作说明见 [README.md](README.md)，二者分工：**用户怎么用看 README，代码怎么改看这里。**

## 仓库结构

Cargo workspace，三个成员：

| crate | 类型 | 职责 |
|---|---|---|
| `crates/media-box-core` | 库 | 媒体扫描、输出路径、VMAF 目标搜索、SVT-AV1 编码、终端 UI 等全部逻辑；不依赖 clap，通过入参结构与二进制解耦 |
| `crates/media-box` | 二进制 | `media-box video-compress` 的 CLI 解析与启动 |
| `crates/image-convert` | 二进制 | `image-convert` 的 CLI 与纯 Rust 图片转换引擎 |

依赖方向：两个二进制都依赖 `media-box-core`；`image-convert` 复用 core 的 `collect_files` / `ScannedFile` 与 `OutputNames`。

**core 的 feature 分层**：`app`（默认开启）门控 `compressor`、`ui` 与 `interrupter::install`——它们需要 crossterm/ctrlc。纯计算下游用 `default-features = false` 关掉，`image-convert` 即如此，其依赖树不含 crossterm/ctrlc。新增「只有二进制需要」的能力时放进 `app`，不要无条件塞进库。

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

## 压缩流水线与阶段

阶段顺序定义在 `report::Stage`，枚举顺序即执行顺序：

```
元数据 → 场景采样 → 颗粒强度分析 → CRF 搜索 → 正式编码
```

终端界面按阶段展示：`✓` 已完成、转圈表示当前阶段、`·` 未开始；每个阶段行显示该阶段耗时，`正式编码` 阶段另显示进度条、百分比与剩余时间。默认（精简模式）只到这一层；`--verbose` 时才显示阶段内附加说明（如「CRF 32.00 · 样本 2/6 · 同规格 · VMAF 测量」，由 `Event::Stage::detail` / `Event::Note` 提供，渲染层按 `UiOptions::verbose` 门控）与编码参数栏：宽终端（≥100 列）阶段栏与参数栏并排，窄终端纵向堆叠；参数栏按流水线推进逐步填入 preset、目标 VMAF、关键帧策略、film-grain、CRF、分辨率与帧率（见 `report::JobParams`）。CRF 搜索的轮次行带口径、分数与当时区间（如「第 4 轮 · CRF 27 · 同规格 86.40 · 区间 [20, 34]」，端点探测轮加「端点」标记），样本测量文案区分同规格/全规格；CRF 定稿后参数栏附带完整依据（如「23.50 · 同规格 89.20 ≥ 目标 88」，由 `crf_search::CrfSearchOutcome` 生成）；双栏宽度按内容自适应，依据行放不下才截断（搜索结束后左栏收缩，右栏有约 75 列可用，完整依据必然放得下）；未降帧时帧率显示「跟随源（23.976）」。header 行持有批次总耗时，footer 只保留成功/失败/待处理/警告计数，不重复时间。

结束汇总按文件成块输出。默认精简模式：状态行、输入/输出路径、核心参数行（`JobParams::compact_fields`：preset · 目标 VMAF · CRF 数值 · 分辨率 · 帧率）、体积变化、源时长与压缩耗时；失败文件保留失败阶段与错误原因（`condense_error`：stderr 超过 4 行时只留首行、省略标记与末 3 行）。`--verbose` 时追加：逐阶段耗时、完整参数快照（`JobParams::display_fields`，含关键帧策略、film-grain 与 CRF 依据）与完整不截断的 ffmpeg 命令，命令超过终端宽度时自动追加逐参数形式。`--commands-file` 归档完整命令到文件（不覆盖已存在文件），是精简模式下获取命令的途径。详细程度由私有枚举 `ui::Detail` 承载（bool 只存在于 CLI 与 `UiOptions::verbose` 边界）。警告两种模式都显示。非 TTY 只输出纯文本总结，精简语义与 TTY 一致。

## CRF 搜索（核心算法）

代码：`crates/media-box-core/src/crf_search.rs`。本节解释「为什么这样搜」，以及每个常数背后的取舍。

### 1. 问题与两个口径

记 `S(c)` 为同规格 VMAF、`F(c)` 为全规格 VMAF，两者都随 CRF 单调递减。搜索要求 `c*` 使 `S(c*) ≈ T`（`T` 为用户目标）；`F` 只在搜索完成后测一次做告警。

| 口径 | 参考帧 | 失真帧 | 含义 |
|---|---|---|---|
| `S` 同规格 | 走样本滤镜链，缩到输出规格 | 样本原样 | 只衡量编码损失 |
| `F` 全规格 | 源原样 | 上采样回源规格 | 编码 + 降规格的总损失 |

**为什么以 `S` 为唯一判据**：用户主动选择降规格（如 4K→720p），这部分画质损失是设定本身而非编码缺陷。`F` 衡量的是「把 720p 放大回 4K 再与原生 4K 比」，高细节素材即使 CRF 1 也只有 50–65 分；若拿 `F` 当门槛，目标 80/90 永远不可达，搜索只能停在下界保底。两口径按各自分辨率选 libvmaf 模型（`3d0h` / `2160`），分数不在同一观看条件尺度上，也不能用标定互相反解。搜索完成后 `compressor.rs` 单独测一次 `F`，低于目标只发 warning，文案明确「来自降规格损失」。

### 2. 单调性 → 二分 + 割线混合

`S` 单调递减，区间不变式：`S(low) ≥ T` 且 `S(high) < T`。每轮取中点即可减半；再用最近两点割线外推加速：

```text
k        = (S₂ - S₁) / (c₂ - c₁)      ← 单位「分 / CRF」，负数
c_interp = c₂ + (T - S₂) / k
```

只信任 `k ∈ (-10, -0.1)`（`trusted_slope`），避开平台区分母趋零与断崖区噪声放大。

```text
c_bisect = (low + high) / 2
c_mixed  = 0.7 · c_bisect + 0.3 · c_interp     ← 保守为主，插值为辅
c_next   = clamp(c_mixed, low, high)            ← 保险 1：不出区间
         = clamp(·, c_prev ± max_step)          ← 保险 2：单轮步长
         → 吸附 0.25 网格                        ← 保险 3：与 CRF 类型一致
         → 与 c_prev 相同或越界则退回 c_bisect    ← 保险 4：保证有进展

max_step = clamp((high - low) / 2, 0.5, 8.0)
```

权重偏二分，是因为样本 VMAF 有 ±0.5~1 的噪声，割线对噪声敏感而二分永远安全。

### 3. 收敛与终止

| 条件 | 判据 | 说明 |
|---|---|---|
| 命中窗口 | `S ∈ [T, T+1]` | 只向上放宽：略好于目标可接受 |
| 区间收敛 | `high - low ≤ 0.5` | 网格 0.25，再分没有意义 |
| 轮次上限 | `round ≥ 12` | 病态曲线兜底（正常 5~7 轮） |

命中窗口返回命中点；区间收敛/轮次上限退回下界 `low`（下界有**达标**不变式 `S(low) ≥ T` 背书）。

### 4. 一个完整的例子

合成曲线 `S(c) = 100 - 0.8(c-10)`，目标 88：

| 轮次 | 动作 | CRF | S | 区间 | 说明 |
|---|---|---|---|---|---|
| 1 | 测下界 | 20.0 | 92.0 | [20, 50] | 达标 |
| 2 | 测上界 | 50.0 | 68.0 | [20, 50] | 未达标 |
| 3 | 候选 | 42.0 | 74.4 | [20, 42] | interp=22.5、mid=35、mixed=31.3，步长上限 8 → 42 |
| 4 | 候选 | 34.0 | 80.8 | [20, 34] | mixed=28.8，步长 8 → 34 |
| 5 | 候选 | 27.0 | 86.4 | [20, 27] | mixed=26.0，步长 7 → 27 |
| 6 | 候选 | 23.5 | 89.2 | [20, 27] | 落入 [88, 89]，命中 |

共 6 次同规格测量；搜索结束后 1 次全规格测量只做告警。

### 5. 流程

```mermaid
flowchart TD
    A["测 S(low)"] -->|失败| Z1["返回 low"]
    A -->|"S < T"| Z1
    A --> B["测 S(high)"]
    B -->|失败| Z1
    B -->|"S ≥ T"| Z2["返回 high"]
    B --> C["next_crf：0.7·二分 + 0.3·割线 + 四道保险"]
    C --> D["测 S"]
    D -->|失败| Z1
    D -->|"S ∈ [T, T+1]"| E["返回命中点"]
    D --> F["更新 low / high"]
    F -->|"区间 ≤ 0.5 或轮次 ≥ 12"| Z1
    F -->|否则| C
    E --> W["调用方单独测一次 F：低于目标只告警"]
    Z1 --> W
    Z2 --> W
```

### 6. 常数与成本

| 常数 | 值 | 作用 | 调大的后果 |
|---|---|---|---|
| `MAX_SEARCH_ROUNDS` | 12 | 轮次上限 | 病态曲线更慢 |
| `TARGET_SCORE_TOLERANCE` | 1.0 | 命中窗口宽度 | 更早收敛，体积更大 |
| `MIN_SEARCH_SPAN` | 0.5 | 区间收敛阈值 | 更多轮 |
| 混合权重 | 0.7 / 0.3 | 二分 : 割线 | 更激进（快但抖） |
| 单轮步长 | 0.5 ~ 8.0 | 防震荡 | 更激进 |

单次搜索成本 ≈ `(2 + R) × 样本数` 次编码 + 同数量 VMAF 测量，`R` 为搜索轮次；再加 1 组样本的全规格告警测量。3 样本、6 轮 ≈ 21 次编码。

### 7. 已知取舍

- 命中窗口返回命中点，体积更小；区间收敛/轮次上限退回的 `low` 有 `S(low) ≥ T` 不变式背书，端点探测触发的下界保底（`S(low) < T` 或测量失败）无背书，靠「最优画质 CRF」的降级语义兜底。
- 全规格只告警不调参：降规格素材的 `F` 可能远低于目标，这是设定而非 bug；提示文案必须说清。
- 步长上限 8 在起点远离答案时仍可能多走 1~2 轮，换来的是抗噪。

### 搜索初始区间

按输出**显示**像素数给出（变形 SAR 按显示面积分档）：4K 24–55、2K 22–52、1080p 20–50、720p 18–45、更低 16–40（见 `suggest_crf_range_by_pixels`）。

## 场景采样

- `ffmpeg -vf scdet` 全片扫切点；相邻切点间隔 < 1s 视为同一簇，只保留分数最高者。
- 按切点切分场景，丢弃时长 < 2s、与片头/片尾 5% 重叠的场景。
- 取最长的至多 3 个场景，各取中点，单个样本最多 20s。
- 全片 ≤ 100s 时只取全片中点样本（最多 20s）。
- 检测失败、无切点或无可用场景：退化为 1/4、1/2、3/4 位置采样，各最多 20s。

实现：`scene_detect.rs`（解析 scdet 日志）、`scene_sampler.rs`（规划与回退）。

## film-grain

- 每个样本取约 2s，用 `signalstats` 输出 YDIF，计算均值与变异系数 CV。
- 置信阈值动态计算：`clamp(0.5 + 0.2 × min(ydif / 15, 1), 0.5, 0.7)`。
- 高置信样本数 ≥ `max(1, ceil(K/2))` 时取这些样本的中位数，否则取全部有效样本的中位数。
- YDIF 代表值映射：< 1 → 0，1–3 → 4，3–8 → 8，8–15 → 12，> 15 → 15。
- 分析失败或样本全失效：`film-grain=8`。

实现：`ydif_probe.rs`（探测）、`ydif_stats.rs`（统计与映射）、`film_grain.rs`（汇总）。

## VMAF 两口径

`vmaf.rs` 按 `VmafMeasureMode` 构造 libvmaf 滤镜图。同规格的参考支路直接复用 `settings.video_filter()`，与样本编码走完全相同的滤镜链，只衡量编码损失；全规格把失真帧放大回源分辨率，衡量编码 + 降规格的总损失，只在搜索完成后测一次做告警。

**两路都不重采样，只对齐时间轴起点**（`setpts=PTS-STARTPTS`）。帧的对应关系由**样本编码的 `-fps_mode passthrough`** 保证：样本帧携带源片原始时间戳，libvmaf 的 framesync 按时间戳配对，失真帧必然对上它所来自的那一源帧。

不要在滤镜图里加 `fps` 或 `setpts=N/FRAME_RATE/TB`，两者都会引入错帧且**不会报错**：

| 写法 | 后果 | 实测 |
|---|---|---|
| 两路加 `fps` | 各按自己时间戳重采样，选到的不是同一批帧 | VFR 同规格 98.65 → 95.36 |
| 降帧时失真路加 `fps=源帧率` | 复制出的帧被拿去对比相邻源帧 | 全规格 89.14 → 57.42 |
| `setpts=N/FRAME_RATE/TB` | 非恒定帧率链路取不到 `FRAME_RATE`，静默算错 | VFR 同规格 98.65 → 69.33 |

样本编码默认是 CFR（ffmpeg 会把 VFR 源重采样成 CFR），那样样本时间戳与原始参考路对不上，VFR 源上全规格会掉到 32.35。加 `-fps_mode passthrough` 后恢复为 90.20。滤镜链里的 `fps=` 会自行定出恒定帧率，不受影响。`output_resolution()` 按 ffmpeg `scale` 语义反算实际尺寸（coded AR 取更紧的一维、`force_divisible_by=2` 取最近偶数），原先直接取目标边界会在 DCI 4K→720p、横屏→竖屏目标等场景选错 CRF 区间和模型。`-r` 的两个值按「主维度x次维度」解释：目标框先按源朝向旋转（`ResolutionDownScaling::oriented_target`，竖屏源 + 横屏目标 → 框转为高x宽；正方形源不交换），再做框内等比缩小——否则跨朝向会把画面缩得过小（如竖屏 2K 配 720p 会得到 406x720）。`probe.rs` 读 `sample_aspect_ratio` 与显示矩阵：90°/270° 旋转按 ffmpeg 解码后的显示朝向交换宽高并反转 SAR；显示矩阵优先于旧式 `TAG:rotate` 标签。ffprobe 报的是 coded 尺寸，不换算会让全规格的 scale 目标横竖颠倒。

模型按被测口径的分辨率各自选择：4K 用 `vmaf_v1.0.16_1d5h_2160`，其余用 `vmaf_v1.0.16_3d0h`。两口径分数不在同一观看条件尺度，**不做跨口径标定**。

`SampleMeasurer::full_spec_is_distinct` 现在只决定要不要发全规格告警（未降规格时两口径等价，无需再测）。

VMAF 测量意图是**颗粒合成后的最终观感**：`crf_probe.rs` 的 `build_vmaf_command` 两路都不加 `-export_side_data +film_grain`，让失真帧与源片按各自码流正常合成颗粒。该选项是 per-input 的，单侧设置会造成两路颗粒口径不一致。

ffmpeg 命令统一由 `ffmpeg_args::FfmpegCommand` 组装：方法调用顺序即参数顺序（`-ss` 在 `-i` 前后语义不同，构建器刻意不重排），覆盖 VMAF 测量、样本编码、scdet、YDIF 探测与正式编码五路。ffprobe 是不同工具、仅一处调用，不纳入该构建器。所有命令组装都是纯函数，用 `get_args()` 完整序列断言锁定参数顺序，不启动 ffmpeg。`process::display_command` 对含空白的参数加引号，保证展示的命令可直接重放。

## 编码参数

`libsvtav1`，`-preset <p>`，`-crf <crf>`，`yuv420p10le`；音频 `-c:a copy`；缩放与限帧通过 `scale=...:flags=lanczos` 和 `fps=` 滤镜完成。滤镜顺序：先 `fps` 再 `scale`，链更短、缩放输入更少。

关键帧策略由 `--gop`（`encoder::GopMode`，默认 `archive`）决定，样本编码与正式编码必须同口径（都走 `Av1EncodeArgs::with_gop`）：

| 模式 | 命令差异 | 语义 |
|---|---|---|
| `archive` | `-flags -cgop` + `svtav1-params` 带 `keyint=-1` | 无限 GOP + open GOP，仅切镜处插 I 帧 |
| `edit` / `stream` | `-g <round(间隔秒 × 输出帧率)>`，不传 `-flags`（保留 ffmpeg 默认 `+cgop` → closed GOP），`svtav1-params` **不带 keyint** | 周期关键帧（间隔 1 秒 / 2 秒，秒数只体现在 help 文案里）；`gop` 单位是帧，`-g N` 映射为 `intra_period_length = N-1` |
| `vod` | 既不传 `-g` 也不带 keyint | 沿用 SVT-AV1 库默认 `--keyint -2`（约 5 秒上限）+ closed GOP |

不变量：`svtav1-params` 在 ffmpeg 侧于 avctx 参数之后解析、最后生效，写 `keyint` 会覆盖 `-g`，所以周期/自动模式绝不能在 params 里带 keyint；`archive` 依赖 `-flags -cgop` 关闭 closed GOP，非 archive 模式则依赖 ffmpeg libsvtav1 的默认 `flags +cgop`（`intra_refresh_type=2`）。

## 进程与进度

- `process.rs` 以 50ms 轮询子进程输出，按流分发行；超长行截断、stderr 保留最近 200 行，取消请求能在轮询间隔内被响应。
- `progress.rs` 解析 `-progress pipe:1` 的 `out_time_ms` / `total_size` / `progress`，算出百分比与 ETA；只在变化达到 `MIN_DELTA_PERCENT` 时发射，避免刷屏。
- 编码失败或取消时删除半成品输出（`encode_job.rs`）。

## 取消

`interrupter.rs` 用 `Canceller` 区分「用户取消」与普通失败。第一次 `Ctrl+C` 置位取消标记，各阶段检测到后返回 `Cancelled`；第二次 `Ctrl+C` 直接 `process::exit(1)`。锁中毒时仍读取内部状态，保证信号线程不 panic。

## image-convert 架构

- `format.rs`：格式表（只含常用格式 png/jpg/jpeg/gif/webp/bmp），定义 `TargetFormat`、扩展名解析与 `--list-formats` 能力矩阵。

**格式能力单一事实源**：`STANDARD_TABLE` 的每一项带 `Encoder` 策略（`Jpeg` / `Png` / `WebP` / `Generic`），`supports_quality`、`encode_to_buffer` 的编码分支、`image_extensions()` 扫描清单、`-f` 帮助文案**全部从该表派生**。新增或调整格式只改表一处；不要在别处再硬编码 `ImageFormat` 分支或扩展名清单。
- `codecs.rs`：输入解码接入层，直接用 image 内置解码器，无扩展格式桥接。
- `convert.rs`：批量转换引擎。收集 → 为整批预留输出路径 → 工作池并发执行 → 按源路径排序返回结果；支持 `--dry-run` / `--meta list`。
- `metadata.rs`：通过 image 解码器读 EXIF / ICC 原始字节，支持 `keep` / `strip` / `list`。
- `output_path.rs`：按 `-o` 镜像目录结构推导输出路径。
- `report.rs`：逐文件结果与汇总打印。

编码策略（`convert.rs` 的 `encode_to_buffer`）：按格式表的 `Encoder` 字段分派——`Jpeg` 用可配置质量；`Png` 在 `--optimize` 时启用最高无损压缩、`keep` 透传 EXIF/ICC；`WebP` 走无损编码并透传元数据（输入先降到 8 位）；`Generic` 走 image crate 通用写出，元数据不生效。写盘采用同目录临时文件 + 重命名，避免失败留下半截输出。

## 测试约定

### 运行

```bash
cargo test                      # 全部
cargo test --test crf_search    # 只跑搜索策略的行为测试
cargo test --test media_scan    # 只跑媒体扫描行为测试
cargo test --test performance   # 只跑性能预算测试
cargo test --test progress      # 只跑进度解析与 ETA 行为测试
cargo test --lib                # 只跑模块内单元测试
cargo bench -p media-box-core   # 进程内基准（Criterion，harness = false）
cargo clippy --all-targets
cargo fmt --check
```

测试**不需要 ffmpeg**：搜索逻辑用合成曲线驱动，解析逻辑用固定文本驱动。

### 性能测量

- **基准与预算测试分离**：`benches/media_box_core.rs` 用 Criterion 测墙钟时间（解析、节流、采样规划、统计、滤镜拼接、目录扫描、CRF 搜索状态机）；`tests/performance.rs` 与 `tests/crf_search.rs` 用确定性断言测次数/规模上界（进度发射、样本数、搜索测量次数、输出名预留的哈希次数）。前者回答「多快」，后者回答「会不会突然变慢」，别混在一起。
- **墙钟只做本机诊断，不做门禁**：Criterion 不产生 pass/fail，`cargo bench` 不进 CI。设备与机器状态会让同机 10 天前后的数字漂移 20%（实测 `sampler/plan` +21.7%，期间代码未动）。只信「同机、连续、同一 target 目录」的改前/改后 A/B；跨天或跨机比较前先重跑基线。会退化成 O(N²) 的复杂度风险交给预算测试，不要指望墙钟发现。
- **含时间参数的基准必须喂累计时间**：`ProgressEmitter::update` 的 elapsed 若传常量，滑动窗口永不淘汰、ETA 恒停在 warmup（span < 5s），基准只测到空转路径。同理，吞吐量口径要与被测对象一致（解析按字节、节流按样本）。
- **禁止外部进程**：基准和性能测试不得启动 ffmpeg / ffprobe 或任何子进程。依赖编码与 VMAF 的阶段由 `SampleMeasurer` 的合成实现驱动；需要真实二进制的 e2e 只属于 `image-convert`，且只驱动本地编译产物与仓库内静态图片。
- **benchmark target 必须 `harness = false`**：`crates/media-box-core/Cargo.toml` 为 `media_box_core` 声明了 `[[bench]]`，否则 cargo 用 libtest 接管，Criterion 的 `main` 不会执行，`cargo bench` 会静默跑 0 个基准。
- **双向编译**：基准依赖 hotpath 的 Criterion 适配层（`hotpath::criterion`），改动后要同时通过 `cargo check --all-targets` 与 `cargo check --all-targets --features hotpath-alloc`，确认 feature 门控两侧都完整。
- **本机若 `cargo bench` 以 exit 5、零输出失败**：是 `target/` 下的二进制被执行策略拒绝，把二进制复制到别处运行即可，与代码无关。

### 副作用与夹具

- **临时目录统一在工作区内**：单元测试用 `TestDir`（`crates/image-convert/tests/support/test_dir.rs`）在 `crates/image-convert/.tmp-tests/` 下建目录，进程内序号 + 进程号保证并行测试互不冲突，`Drop` 自动删除；`media-box-core` 的测试同理只用项目内 `.tmp-tests/`。**不写系统临时目录**，也便于在文件系统受限的沙箱下运行。
- **端到端夹具是仓库内的静态图片**：`crates/image-convert/tests/fixtures/` 存放真实图片（png/jpg/webp 等常用格式）。集成测试 `tests/e2e.rs` 直接以这些本地文件为输入，驱动编译出的 `image-convert` 二进制（通过 `CARGO_BIN_EXE_image-convert` 定位）。**测试不联网、不下载**；需要新样本就放进该目录，不要在测试代码里发起网络请求。
- 断言只针对用户可观察的事实：输出文件是否存在、尺寸是否与源一致、能否解码，不约束内部中间值。

### 原则

1. **断言用户能观察到的事实**：同规格 VMAF 是否达标、文件落在哪、`-d` 扫到哪些文件；不约束「第 3 轮用的是哪个 CRF」。
2. **改实现不该改测试**：换公式、调常数、换收敛路径时测试应保持绿。如果每次重构都要改测试，多半是测试写错了层次。
3. **一个契约一条测试**：同一契约的多个等价类合并进一条用例，用循环表达。
4. **崩溃回归单独留一条**：短视频、越界切点、取消——这些是真实踩过的 panic，值得独立用例。
5. **不测私有中间值**：私有类型的中间状态（候选序列）由行为测试间接覆盖。

### 不测什么

- **真实 ffmpeg 编码 / VMAF 测量**：依赖外部二进制与特定素材，属于手动验收。
- **终端渲染快照**：字符画对终端尺寸敏感，维护成本高于收益。
- **精确搜索轨迹与轮次计数**：调参即红，是实现细节。

### 新增测试的检查清单

- [ ] 断言的是「用户看到的结果」，还是「某次调用的中间值」？
- [ ] 把算法换成另一种写法，这条测试会不会红？会 → 大概率测的是实现。
- [ ] 失败信息能直接看出用户受了什么影响吗？
- [ ] 能不能用一条参数化用例替代三条？

## 参考数据（ffmpeg_examples/）

存放解析代码所依赖的外部格式样本与说明，供 Agent 核对字段/文本契约，不要随意改动：

- `progress pipe example.txt`：`ffmpeg -progress pipe:1` 的原始输出，对应 `progress.rs` 的解析逻辑。
- `ffprobe params explain.md`：ffprobe 流/格式字段含义，对应 `probe.rs`。
- `metadata.jsonc`：ffprobe JSON 输出样本。
- `scdet example.txt` : `ffmpeg -vf scdet` 的输出样本。    

## 注释与文档约定

- 注释面向**理解代码的 Agent**：记录不变量、外部文本契约（ffmpeg/ffprobe 的字段与日志格式）、非显然的取舍和「为什么」。不要复述代码本身就能读出的内容。
- 公共类型、函数、常量尽量有 `///` 文档；模块开头用 `//!` 说明职责与关键约束。
- 常量集中定义并解释其含义与调大的后果，见 `crf_search.rs`。
- 用户可见的文案（CLI 报错、界面提示）是对外契约，改动需有意为之。

## 改动须知

- `crates/media-box/src/cli.rs` 的参数表与 `README.md` 的参数表必须一一对应，改参数要同时改两处。
- 改动算法常数、收敛判据、采样或编码参数时，同步更新本文件的对应章节。
- `media-box-core` 不依赖 clap：新增选项先在 core 的入参结构落地，再由二进制层映射，保持库与 CLI 解耦。

## 依赖特性约定

所有依赖在 `Cargo.toml` 中**关闭默认特性**（`default-features = false`），只显式启用代码实际用到的特性，避免引入无用依赖与编译开销。改依赖或新增用法时，先核对所用特性是否仍在启用列表里。当前各依赖保留的特性：

| 依赖 | 保留的特性 | 说明 |
|---|---|---|
| `anyhow` | `std` | 使用 `Result` / `Context`，默认的 `std` 必需 |
| `clap` | `std`、`help`、`usage`、`error-context`、`cargo` | `cargo` 是 `command!()` 宏的硬依赖；`derive`/`color`/`suggestions`/`unicode` 未使用，已关闭 |
| `crossterm` | `windows` | Windows 平台必需（crossterm 在 Windows 上无此特性会直接 `compile_error!`）；`events`/`bracketed-paste` 等未使用。该特性对应的依赖按 `cfg(windows)` 目标限定，非 Windows 平台不编译 |
| `thiserror` | `std` | 默认的 `std` 必需 |
| `image` | `bmp`、`gif`、`jpeg`、`png`、`webp` | 只启用格式表覆盖的常用格式；`rayon` / `default-formats` 关闭 |
| `ctrlc` | （无默认特性） | 仅提供 `termination`，未启用 |

注意：`image` 只启用上述常用格式特性。个人工具定位下不再支持 avif/tiff/jxl/heic 等格式；新增格式需同时更新 `format.rs` 的格式表与 `Cargo.toml` 的 `image` 特性。
