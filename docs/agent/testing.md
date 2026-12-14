# 测试约定

> 索引与门禁见 [AGENTS.md](../../AGENTS.md)。测试哲学属于判断层，改动前读完。

## 运行

门禁是 `scripts/gate.sh`（唯一入口），它已经包含下面这些命令，并且处理了本机「`target/` 下二进制被拒」的问题。单独跑某一步时：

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

## 性能测量

- **基准与预算测试分离**：`benches/media_box_core.rs` 用 Criterion 测墙钟时间（解析、节流、采样规划、统计、滤镜拼接、目录扫描、CRF 搜索状态机）；`tests/performance.rs` 与 `tests/crf_search.rs` 用确定性断言测次数/规模上界（进度发射、样本数、搜索测量次数、输出名预留的哈希次数）。前者回答「多快」，后者回答「会不会突然变慢」，别混在一起。
- **墙钟只做本机诊断，不做门禁**：Criterion 不产生 pass/fail，`cargo bench` 不进 CI。设备与机器状态会让同机 10 天前后的数字漂移 20%（实测 `sampler/plan` +21.7%，期间代码未动）。只信「同机、连续、同一 target 目录」的改前/改后 A/B；跨天或跨机比较前先重跑基线。会退化成 O(N²) 的复杂度风险交给预算测试，不要指望墙钟发现。
- **含时间参数的基准必须喂累计时间**：`ProgressEmitter::update` 的 elapsed 若传常量，滑动窗口永不淘汰、ETA 恒停在 warmup（span < 5s），基准只测到空转路径。同理，吞吐量口径要与被测对象一致（解析按字节、节流按样本）。
- **禁止外部进程**：基准和性能测试不得启动 ffmpeg / ffprobe 或任何子进程。依赖编码与 VMAF 的阶段由 `SampleMeasurer` 的合成实现驱动；需要真实二进制的 e2e 只属于 `image-convert`，且只驱动本地编译产物与仓库内静态图片。这条由 `scripts/check.rs` 的 `shapes` 检查。
- **benchmark target 必须 `harness = false`**：`crates/media-box-core/Cargo.toml` 为 `media_box_core` 声明了 `[[bench]]`，否则 cargo 用 libtest 接管，Criterion 的 `main` 不会执行，`cargo bench` 会静默跑 0 个基准。这条由 `scripts/check.rs` 的 `shapes` 检查。
- **双向编译**：基准依赖 hotpath 的 Criterion 适配层（`hotpath::criterion`），改动后要同时通过 `cargo check --all-targets` 与 `cargo check --all-targets --features hotpath-alloc`，确认 feature 门控两侧都完整。
- **本机若 `cargo bench` 以 exit 5、零输出失败**：是 `target/` 下的二进制被执行策略拒绝。`scripts/gate.sh` 已把 `CARGO_TARGET_DIR` 指到工作区外，直接用它的环境即可。

<!-- guard: crates/media-box-core/tests/performance.rs::output_name_reservation_stays_linear -->

## 副作用与夹具

- **临时目录统一在工作区内**：单元测试用 `TestDir`（`crates/image-convert/tests/support/test_dir.rs`）在 `crates/image-convert/.tmp-tests/` 下建目录，进程内序号 + 进程号保证并行测试互不冲突，`Drop` 自动删除；`media-box-core` 的测试同理只用项目内 `.tmp-tests/`。**不写系统临时目录**，也便于在文件系统受限的沙箱下运行。
- **端到端夹具是仓库内的静态图片**：`crates/image-convert/tests/fixtures/` 存放真实图片（png/jpg/webp 等常用格式）。集成测试 `tests/e2e.rs` 直接以这些本地文件为输入，驱动编译出的 `image-convert` 二进制（通过 `CARGO_BIN_EXE_image-convert` 定位）。**测试不联网、不下载**；需要新样本就放进该目录，不要在测试代码里发起网络请求。
- 断言只针对用户可观察的事实：输出文件是否存在、尺寸是否与源一致、能否解码，不约束内部中间值。

## 原则

1. **断言用户能观察到的事实**：同规格 VMAF 是否达标、文件落在哪、`-d` 扫到哪些文件；不约束「第 3 轮用的是哪个 CRF」。
2. **改实现不该改测试**：换公式、调常数、换收敛路径时测试应保持绿。如果每次重构都要改测试，多半是测试写错了层次。
3. **一个契约一条测试**：同一契约的多个等价类合并进一条用例，用循环表达。
4. **崩溃回归单独留一条**：短视频、越界切点、取消——这些是真实踩过的 panic，值得独立用例。
5. **不测私有中间值**：私有类型的中间状态（候选序列）由行为测试间接覆盖。

## 不测什么

- **真实 ffmpeg 编码 / VMAF 测量**：依赖外部二进制与特定素材，属于手动验收。
- **终端渲染快照**：字符画对终端尺寸敏感，维护成本高于收益。
- **精确搜索轨迹与轮次计数**：调参即红，是实现细节。

## 新增测试的检查清单

- [ ] 断言的是「用户看到的结果」，还是「某次调用的中间值」？
- [ ] 把算法换成另一种写法，这条测试会不会红？会 → 大概率测的是实现。
- [ ] 失败信息能直接看出用户受了什么影响吗？
- [ ] 能不能用一条参数化用例替代三条？
