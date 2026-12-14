# image-convert 架构

> 代码：`crates/image-convert/src/`。索引见 [AGENTS.md](../../AGENTS.md)。

- `format.rs`：格式表（只含常用格式 png/jpg/jpeg/gif/webp/bmp），定义 `TargetFormat`、扩展名解析与 `--list-formats` 能力矩阵。
- `codecs.rs`：输入解码接入层，直接用 image 内置解码器，无扩展格式桥接。
- `convert.rs`：批量转换引擎。收集 → 为整批预留输出路径 → 工作池并发执行 → 按源路径排序返回结果；支持 `--dry-run` / `--meta list`。
- `metadata.rs`：通过 image 解码器读 EXIF / ICC 原始字节，支持 `keep` / `strip` / `list`。
- `output_path.rs`：按 `-o` 镜像目录结构推导输出路径。
- `report.rs`：逐文件结果与汇总打印。

**格式能力单一事实源**：`STANDARD_TABLE` 的每一项带 `Encoder` 策略（`Jpeg` / `Png` / `WebP` / `Generic`），`supports_quality`、`encode_to_buffer` 的编码分支、`image_extensions()` 扫描清单、`-f` 帮助文案**全部从该表派生**。新增或调整格式只改表一处；不要在别处再硬编码 `ImageFormat` 分支或扩展名清单。

## 编码策略

`convert.rs` 的 `encode_to_buffer`：按格式表的 `Encoder` 字段分派——`Jpeg` 用可配置质量；`Png` 在 `--optimize` 时启用最高无损压缩、`keep` 透传 EXIF/ICC；`WebP` 走无损编码并透传元数据（输入先降到 8 位）；`Generic` 走 image crate 通用写出，元数据不生效。写盘采用同目录临时文件 + 重命名，避免失败留下半截输出。

## 不变量

<!-- guard: crates/image-convert/src/format.rs::scan_extensions_are_derived_from_the_table -->
<!-- guard: crates/image-convert/src/format.rs::quality_support_is_derived_from_the_encoder -->
- 能力矩阵（扩展名清单、是否支持质量、帮助文案）只能从 `STANDARD_TABLE` 派生，测试会比对派生结果。
- 新增格式必须同时改 `format.rs` 的表与 `Cargo.toml` 的 `image` 特性；只改一处会导致运行期解码失败。
