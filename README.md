# media-box

Rust 编写的媒体处理工作区，包含两个独立的命令行工具。

- `media-box`：按感知质量压缩视频。给定目标 VMAF 分数，它在场景样本上搜索刚好达标的 CRF，再用选定 CRF 正式编码整片。编码器固定为 SVT-AV1（`libsvtav1`）。
- `image-convert`：批量转换图片格式。纯 Rust 实现，不依赖外部编码器，支持 png、jpg、jpeg、gif、webp、bmp 互转。

## 环境要求

- Rust 2024 edition，rustc 1.95 及以上。代码使用 `cfg_select!` 与 let-chains。
- `image-convert` 不需要其他依赖。

只有 `media-box` 需要：

- `ffmpeg` 与 `ffprobe` 在 `PATH` 中。
- ffmpeg 编译时启用 `--enable-libsvtav1` 与 `--enable-libvmaf`。
- libvmaf 3.2 及以上版本，提供 `vmaf_v1.0.16_3d0h` 与 `vmaf_v1.0.16_1d5h_2160` 模型。

## 构建

```bash
cargo build --release
```

构建产物：

- `target/release/media-box`
- `target/release/image-convert`

## 快速开始

压缩单个视频：

```bash
media-box video-compress -i D:\videos\a.mkv
```

把目录中的图片转换为 WebP：

```bash
image-convert -i D:\images -f webp
```

首次使用时先读对应的操作指南。完整参数见参考页。

## 文档

- [压缩视频（操作指南）](docs/how-to/video-compress.md)
- [转换图片（操作指南）](docs/how-to/image-convert.md)
- [video-compress 参考](docs/reference/video-compress.md)
- [image-convert 参考](docs/reference/image-convert.md)
- [领域术语表](GLOSSARY.md)

## 开发与测试

```bash
cargo test                      # 全部
cargo test --test crf_search    # 只跑搜索策略的行为测试
cargo test --test media_scan    # 只跑媒体扫描行为测试
cargo test --test performance   # 只跑性能预算测试（次数与规模上界）
cargo test --test progress      # 只跑进度解析与 ETA 行为测试
cargo test --lib                # 只跑模块内单元测试
cargo bench -p media-box-core   # 进程内基准（Criterion）
cargo clippy --all-targets      # 建议与测试一起跑
cargo fmt --check
```

`media-box` 的搜索与解析逻辑由合成曲线和固定文本驱动。`image-convert` 为纯 Rust 实现，端到端测试直接使用仓库自带的图片样本（`crates/image-convert/tests/fixtures/`）。两套测试都不需要外部二进制，也不联网。测试临时文件只写在项目内的 `.tmp-tests/`，结束后自动删除。

运行时 CRF 搜索的样本写在系统临时目录的 `media-box-<pid>/` 下。正常结束时样本随进程清理；第二次按 `Ctrl+C` 强退时工具也会主动清除，不污染输出目录。

性能测量不依赖 ffmpeg 或 ffprobe。基准（`crates/media-box-core/benches/media_box_core.rs`）只测日志解析、进度节流、场景规划、统计、滤镜拼接、目录扫描和 CRF 搜索状态机等纯计算路径。需要编码与 VMAF 测量的阶段由合成测量器驱动，不会启动外部进程。性能预算测试（`tests/performance.rs`、`tests/crf_search.rs`）约束发射次数、样本数量与测量次数上界，防止成本失控。

## 参考文档

- SVT-AV1 官方文档：<https://gitlab.com/AOMediaCodec/SVT-AV1/-/blob/master/Docs>
- HandBrake 文档：<https://handbrake.fr/docs/en/1.11.0/>
- FFmpeg 文档：<https://ffmpeg.org/documentation.html>

## 许可证

MIT。
