# 压缩视频

本指南说明如何用 `media-box video-compress` 压缩一个或一批视频。

## 准备

- 确认 `ffmpeg` 与 `ffprobe` 在 `PATH` 中，且 ffmpeg 启用了 `libsvtav1` 与 `libvmaf`。环境要求见 [README](../../README.md#环境要求)。
- 用 `cargo build --release` 构建。下文命令假定 `media-box` 可执行文件在 `PATH` 中。

## 压缩单个文件

运行：

```bash
media-box video-compress -i D:\videos\a.mkv
```

默认目标 VMAF 为 91，preset 为 4，输出写到源视频所在目录。正式编码前，CRF 搜索会对每个场景样本反复编码并测量 VMAF，因此单片耗时明显高于单纯转码，4K 长片尤其明显。

完整命令格式：

```bash
media-box video-compress -i <输入路径...> [选项]
```

`-i` 可以重复指定。传入目录时，工具按扩展名递归收集视频，不跟随符号链接。绝对路径相同的输入只处理一次。

## 理解目标 VMAF

目标 VMAF 衡量输出分辨率下的成片画质，达标判定只按同规格口径。用 `-r` 降规格时，工具会在搜索后额外测量一次上采样回源分辨率的全规格分数。该分数低于目标时只给出提示。差距来自你主动选择的降规格，降低 CRF 也补不回来。

## 常用操作

### 批量压缩并限制规格

把目录中的视频压到 1080p、30 fps，preset 6，目标 VMAF 93：

```bash
media-box video-compress -i D:\videos -r 1920x1080 -f 30 -p 6 -v 93
```

### 递归多层并指定输出目录

递归两层，把结果写到 `D:\out`：

```bash
media-box video-compress -i D:\videos -d 2 -o D:\out
```

### 保存复现命令

把每个文件的完整 ffmpeg 命令归档到单独的文件：

```bash
media-box video-compress -i D:\videos -o D:\out --commands-file D:\out\commands.txt
```

目标文件已存在时，工具不覆盖它，并打印包含 `命令归档写入失败` 的警告。压缩仍然成功。

### 查看详细报告

加 `--verbose` 后，汇总页额外显示逐阶段耗时、选定 CRF 的依据和完整 ffmpeg 命令，仪表盘显示 CRF 轮次与编码参数栏：

```bash
media-box video-compress -i D:\videos\a.mkv --verbose
```

## 调整参数

| 想要 | 调整 |
|---|---|
| 更小的文件 | 降 `-v`，例如 88 到 90；或降 `-p`，编码更慢，同画质体积更小 |
| 更好的画质 | 升 `-v`，例如 93 到 95 |
| 编码更快 | 升 `-p`，例如 6 到 8；或加 `-r` 降规格 |
| 4K 太慢 | 加 `-r 1920x1080`，搜索和正式编码都会明显变快 |

`-v` 差 1 分通常肉眼难辨，但体积可能差 5% 到 10%。建议先拿一小段素材分别试 91 与 93，再决定目标值。

## 下一步

全部参数、输出格式与失败行为见 [video-compress 参考](../reference/video-compress.md)。
