# 进程、进度与取消

> 代码：`process.rs`、`progress.rs`、`interrupter.rs`、`encode_job.rs`。
> 索引见 [AGENTS.md](../../AGENTS.md)。终端展示见 [pipeline.md](pipeline.md)。

## 进程与进度

- `process.rs` 以 50ms 轮询子进程输出，按流分发行；超长行截断、stderr 保留最近 200 行，取消请求能在轮询间隔内被响应。
- `progress.rs` 解析 `-progress pipe:1` 的 `out_time_ms` / `total_size` / `progress`，算出百分比与 ETA；只在变化达到 `MIN_DELTA_PERCENT` 时发射，避免刷屏。
- 编码失败或取消时删除半成品输出（`encode_job.rs`）。

<!-- guard: crates/media-box-core/tests/performance.rs::progress_emission_is_bounded_by_min_delta -->

## 取消

`interrupter.rs` 用 `Canceller` 区分「用户取消」与普通失败。第一次 `Ctrl+C` 置位取消标记，各阶段检测到后返回 `Cancelled`；第二次 `Ctrl+C` 直接 `process::exit(1)`。锁中毒时仍读取内部状态，保证信号线程不 panic。
