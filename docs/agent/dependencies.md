# 依赖与特性约定

> 索引见 [AGENTS.md](../../AGENTS.md)。新增依赖或打开特性前读本篇。

所有依赖在 `Cargo.toml` 中**关闭默认特性**（`default-features = false`），只显式启用代码实际用到的特性，避免引入无用依赖与编译开销。改依赖或新增用法时，先核对所用特性是否仍在启用列表里。

| 依赖 | 保留的特性 | 说明 |
|---|---|---|
| `anyhow` | `std` | 使用 `Result` / `Context`，默认的 `std` 必需 |
| `clap` | `std`、`help`、`usage`、`error-context`、`cargo` | `cargo` 是 `command!()` 宏的硬依赖；`derive`/`color`/`suggestions`/`unicode` 未使用，已关闭 |
| `crossterm` | `windows` | Windows 平台必需（crossterm 在 Windows 上无此特性会直接 `compile_error!`）；`events`/`bracketed-paste` 等未使用。该特性对应的依赖按 `cfg(windows)` 目标限定，非 Windows 平台不编译 |
| `thiserror` | `std` | 默认的 `std` 必需 |
| `image` | `bmp`、`gif`、`jpeg`、`png`、`webp` | 只启用格式表覆盖的常用格式；`rayon` / `default-formats` 关闭 |
| `ctrlc` | （无默认特性） | 仅提供 `termination`，未启用 |

注意：`image` 只启用上述常用格式特性。个人工具定位下不再支持 avif/tiff/jxl/heic 等格式；新增格式需同时更新 `format.rs` 的格式表与 `Cargo.toml` 的 `image` 特性（见 [image-convert.md](image-convert.md)）。

## 不变量

- 依赖方向：`crates/media-box` 与 `crates/image-convert` 依赖 `media-box-core`，反向不成立；`media-box-core` 的 normal/build 依赖树里不得出现 `clap`（`scripts/check.rs` 的 `shapes` 检查）。
  注意排除 dev-dependencies：`cargo tree -p media-box-core` 的裸输出**会**显示 clap，来源是 `criterion -> hotpath -> clap` 这条 dev 链。
- core 的 `app` feature 门控 `compressor`、`ui` 与 `interrupter::install`（需要 crossterm/ctrlc）。纯计算下游用 `default-features = false` 关掉，`image-convert` 即如此，其依赖树不含 crossterm/ctrlc。新增「只有二进制需要」的能力放进 `app`，不要无条件塞进库。
