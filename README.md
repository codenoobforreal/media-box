# media-box

Rust 编写的媒体处理工作区，包含两个独立的命令行工具：

- **media-box**：按「感知质量」而不是码率压缩视频。给定目标 VMAF 分数，在场景样本上搜索刚好达标的 CRF，再用它正式编码整片。编码器固定为 SVT-AV1（`libsvtav1`）。
- **image-convert**：纯 Rust 的图片批量格式转换工具，不依赖外部编码器，支持 png/jpg/jpeg/gif/webp/bmp 常用格式互转。

## 环境要求

- Rust 2024 edition（rustc ≥ 1.95：使用 `cfg_select!` 与 let-chains）
- `image-convert` 无额外要求

仅 `media-box` 还需要：

- `ffmpeg`、`ffprobe` 在 `PATH` 中
- ffmpeg 编译时启用 `--enable-libsvtav1` 与 `--enable-libvmaf`
- libvmaf ≥ 3.2（提供 `vmaf_v1.0.16_3d0h`、`vmaf_v1.0.16_1d5h_2160` 模型）

## 构建

```bash
cargo build --release
```

产物：

- `target/release/media-box`
- `target/release/image-convert`

## media-box

### 快速开始

```bash
media-box video-compress -i D:\videos\a.mkv
```

默认目标 VMAF 91、preset 4、输出到源视频所在目录。正式编码前的 CRF 搜索会对每个场景样本反复「编码 + 测 VMAF」，因此单片耗时明显高于单纯转码；4K 长片尤其明显。

目标 VMAF 针对的是**输出分辨率下的成片画质**（同规格口径）。若用 `-r` 降规格，工具会在搜索后额外测一次「上采样回源分辨率」的全规格分数；它低于目标只作提示——这部分差距来自你主动选择的分辨率削减，降 CRF 也补不回来。

```bash
media-box video-compress -i <输入路径...> [选项]
```

`-i` 可重复指定，目录会按扩展名递归收集视频（不跟随符号链接，绝对的重复路径会去重）。

### 参数

| 参数 | 说明 | 默认 |
|---|---|---|
| `-i, --input <INPUT>` | 源视频文件或目录，可重复 | 必填 |
| `-r, --resolution <WxH>` | 输出最大分辨率（`x`/`X`/`×` 均可），按「主维度x次维度」解释，目标框朝向自动跟随源（竖屏源输出为高x宽），旋转后两个维度均受约束（近正方形源的次维度也会被小值边约束），超出则按 lanczos 等比缩小、不补黑边 | 跟随源 |
| `-o, --output <DIR>` | 输出目录，不存在会自动创建 | 源视频所在目录 |
| `-d, --depth <N>` | 目录递归深度，0 表示只处理该目录本身 | 0 |
| `-f, --fps <FPS>` | 输出帧率上限 | 跟随源 |
| `-p, --preset <0-13>` | SVT-AV1 preset，数值越大越快、体积越大 | 4 |
| `-v, --vmaf <SCORE>` | 目标 VMAF 分数（v1 体系，1-100） | 91 |
| `-g, --gop <MODE>` | 关键帧策略：`archive`（无限 GOP + open GOP，体积最优，适合本地存档自用）/ `edit`（每 1 秒关键帧 + closed GOP，适合二次剪辑）/ `stream`（每 2 秒关键帧 + closed GOP，适合流媒体分发）/ `vod`（自动约 5 秒上限 + closed GOP，适合网络点播）。非 archive 模式体积会略增，换取随机访问、容错与剪辑友好性；间隔按输出帧率换算成帧，最小粒度是 1 帧，极端低帧率下（如 `-f 1` + `edit`）等于每帧一个关键帧 | archive |
| `--verbose` | 输出全量信息：仪表盘显示 CRF 轮次与编码参数栏，汇总页显示逐阶段耗时与完整 ffmpeg 命令（超宽时自动追加逐参数形式）；默认只输出精简汇总（状态、体积、核心参数），需要命令存档请用 `--commands-file` | 关 |
| `--commands-file <PATH>` | 把每个文件的完整 ffmpeg 命令写入该文件（不覆盖已存在文件），便于归档复现 | 无 |

### 示例

```bash
# 单文件，输出到源视频所在目录
media-box video-compress -i D:\videos\a.mkv

# 批量目录，限制 1080p / 30fps，preset 6，目标 VMAF 93
media-box video-compress -i D:\videos -r 1920x1080 -f 30 -p 6 -v 93

# 递归两层，输出到指定目录
media-box video-compress -i D:\videos -d 2 -o D:\out
```

### 怎么调

| 想要 | 调整 |
|---|---|
| 更小的文件 | 降 `-v`（如 88~90），或降 `-p`（编码更慢，但同画质体积更小） |
| 更好的画质 | 升 `-v`（如 93~95） |
| 编码更快 | 升 `-p`（如 6~8），或加 `-r` 降分辨率 |
| 4K 太慢 | `-r 1920x1080`：搜索和正式编码都会明显变快 |

`-v` 差 1 分通常肉眼难辨，但体积可能差 5%~10%；建议先拿一小段素材试 91 与 93 再决定。

### 输出

- 文件名：`<源文件名>-<yymmddHHMMSS>.mp4`，时间戳为 UTC。
- 位置：`-o` 指定目录或源视频所在目录。
- 运行时仪表盘按阶段显示耗时；`--verbose` 时参数栏展示 preset、目标 VMAF、关键帧策略、film-grain、CRF、分辨率与帧率映射，CRF 搜索的每轮测量都带同规格分数与当前区间，CRF 定稿后附带完整依据（宽度自适应，放不下才截断）。降规格时若全规格分数低于目标，会在警告里单独提示。正式编码的阶段行只显示耗时，进度条、百分比、已用与剩余时间显示在阶段栏下方的独立进度行。
- 进度行的「已用」与 ETA 只从正式编码起点计时，不含前面的搜索阶段；ETA 用最近 15 秒的编码速度估计，起步 5 秒内沿用上次值，场景复杂度变化后约半窗即可反映，停顿或极慢编码时保持旧值避免跳变，上限 99 天。
- 默认（精简模式）总结页按文件输出：状态、输入 / 输出路径、核心参数（preset · 目标 VMAF · CRF · 分辨率 · 帧率）、体积变化、源时长与压缩耗时。失败文件保留失败阶段与错误原因（stderr 过长时只保留首行、省略标记与末 3 行）。
- `--verbose` 时总结页追加：逐阶段耗时、CRF 确定依据、完整不截断的 ffmpeg 命令（超过终端宽度时自动追加逐参数形式）以及仪表盘上的 CRF 轮次与编码参数栏。路径在非命令位置采用中段省略（保留开头与文件名）。
- `--commands-file <PATH>` 把每个文件的完整命令逐行归档，便于复现。
- 输出到管道 / 文件时自动只保留纯文本总结，不写光标控制序列与颜色。

### 中断与失败处理

- `Ctrl+C` 一次：取消当前阶段（含正在运行的 ffmpeg），结束整批；再按一次强制退出（退出码 1），并清除本进程临时样本、恢复终端光标。
- 结束页按「成功 / 失败 / 警告 / 已取消或未处理」分类汇总。
- 元数据读取失败：该文件计为失败，继续下一个。
- 场景检测失败：退化为固定位置采样，不阻塞编码。
- 样本编码 / VMAF 测量失败：单个样本失败会告警并跳过，分数取其余样本的中位数；整轮所有样本都失败则报错，该文件计为失败，不再静默沿用最优 CRF。
- 正式编码失败或取消：删除半成品输出文件。

### 已知限制

- 只处理扩展名白名单内的视频（mp4/mkv/mov/avi/webm 等），不跟随符号链接。
- CRF 搜索对每个样本都做真实编码 + 测量，4K 长片耗时明显。
- 输出时间戳为 UTC，未引入本地时区依赖。
- 依赖 ffmpeg 的 `libvmaf` 模型名，libvmaf 版本过低会使样本测量全部失败，该文件计为失败。

## image-convert

### 快速开始

```bash
image-convert -i D:\images -f webp
```

目标格式用 `-f` 指定；`-i` 可重复，目录按图片扩展名递归收集。默认就地转换，输出到源文件所在目录。

```bash
image-convert -i <输入路径...> -f <目标格式> [选项]
```

### 参数

| 参数 | 说明 | 默认 |
|---|---|---|
| `-i, --input <INPUT>` | 源图片文件或目录，可重复 | 转换时必填 |
| `-o, --output <DIR>` | 输出目录，会镜像源相对 `-i` 的目录结构 | 源所在目录 |
| `-f, --format <FORMAT>` | 目标格式，见下表 | 转换时必填 |
| `-q, --quality <1-100>` | JPEG 有损质量，无损格式忽略 | 85 |
| `-d, --depth <N>` | 目录递归深度，0 表示只看当前目录 | 0 |
| `-j, --jobs <N>` | 并发转换任务数 | CPU 逻辑核数 |
| `--overwrite` | 允许覆盖已存在的输出，默认跳过 | 关 |
| `--dry-run` | 只列出将转换的文件，不写盘 | 关 |
| `--optimize` | PNG 输出启用最高无损压缩 | 关 |
| `--meta <keep/strip/list>` | 源元数据保留、剔除或只列出摘要 | keep |
| `--list-formats` | 打印输出格式清单后退出 | — |

`--list-formats` 与 `--meta list` 只读取信息，不需要 `-f`；其余场景必须显式给出 `-f`。

目标格式：

| 类别 | 格式 |
|---|---|
| 可输出 | png、jpg/jpeg、gif、webp、bmp |

JPEG 使用 `-q`；其余格式为无损，`-q` 不生效。

### 示例

```bash
# 目录转 WebP，就地输出
image-convert -i D:\images -f webp

# 指定输出目录，递归两层，并发 8，JPEG 质量 75
image-convert -i D:\images -f jpg -o D:\out -d 2 -j 8 -q 75

# 只列出，不写盘
image-convert -i D:\images -f png --dry-run

# 覆盖已有输出，PNG 最高压缩
image-convert -i D:\images -f png --overwrite --optimize

# 查看能力矩阵 / 元数据摘要
image-convert --list-formats
image-convert -i D:\images -f png --meta list
```

### 输出

- 文件名：`<源文件名>.<目标扩展名>`。
- 位置：`-o` 指定目录时镜像源相对 `-i` 的目录结构；未指定时输出到源文件所在目录。
- 同批次内同名文件自动追加 `-1`、`-2` 后缀，互不覆盖；磁盘上已存在的文件默认跳过，除非 `--overwrite`。
- 结束打印逐文件结果与汇总（成功 / 跳过 / 失败 / 计划 / 输出字节数）。

### 已知限制

- 个人工具定位，只支持常用格式；用 `--list-formats` 查看完整清单。
- WebP 使用纯 Rust 无损编码，暂不支持有损编码，`-q` 对其无效。
- 元数据保留依赖编码器支持：png / jpg / webp 保留 EXIF/ICC，gif / bmp 不支持；`--meta keep` 读失败只在 stderr 告警。

## 开发与测试

```bash
cargo test                      # 全部
cargo test --test crf_search    # 只跑搜索策略的行为测试
cargo test --test media_scan    # 只跑媒体扫描行为测试
cargo test --test performance   # 只跑性能预算测试（次数/规模上界）
cargo test --test progress      # 只跑进度解析与 ETA 行为测试
cargo test --lib                # 只跑模块内单元测试
cargo bench -p media-box-core   # 进程内基准（Criterion）
cargo clippy --all-targets      # 建议与测试一起跑
cargo fmt --check
```

`media-box` 的搜索与解析逻辑用合成曲线和固定文本驱动；`image-convert` 为纯 Rust，端到端测试直接使用仓库内自带的图片样本（`crates/image-convert/tests/fixtures/`）。二者测试都不需要外部二进制，也**不联网**；测试临时文件只写在项目内的 `.tmp-tests/`，结束自动删除。

运行时 CRF 搜索的样本写在系统临时目录的 `media-box-<pid>/` 下，正常结束随进程清理，二次 `Ctrl+C` 强退时也会主动清除，不污染输出目录。

**性能测量不依赖 ffmpeg/ffprobe**：基准（`crates/media-box-core/benches/media_box_core.rs`）只测日志解析、进度节流、场景规划、统计、滤镜拼接、目录扫描和 CRF 搜索状态机等纯计算路径；需要编码与 VMAF 测量的阶段由合成测量器驱动，不会启动任何外部进程。性能预算测试（`tests/performance.rs`、`tests/crf_search.rs`）约束发射次数、样本数量与测量次数上界，防止成本失控。

## 参考文档

- SVT-AV1 官方文档：<https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/master/Docs>
- HandBrake 文档：<https://handbrake.fr/docs/en/1.11.0/>
- FFmpeg 文档：<https://ffmpeg.org/documentation.html>

## 许可证

MIT。
