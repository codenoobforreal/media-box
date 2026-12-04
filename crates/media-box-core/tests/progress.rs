//! 进度解析与 ETA 的行为契约：边界、窗口速度、warmup、停顿保持与样本淘汰。
//!
//! 发射次数预算另见 `tests/performance.rs`；本文件只测公共可观察行为。

use std::time::Duration;

use media_box_core::progress::{
    FfmpegProgressLineParser, FfmpegProgressSample, MIN_DELTA_PERCENT, ProgressEmitter,
    ProgressSnapshot,
};

/// `out_time_ms` 实际按微秒解释；`progress` 行取值后清空，重复行不再产出样本。
#[test]
fn parser_emits_one_sample_per_progress_line() {
    let mut parser = FfmpegProgressLineParser::default();
    assert_eq!(parser.push_line("out_time_ms=1000000"), None);
    let sample = parser
        .push_line("progress=end")
        .expect("progress 行应产出一条样本");
    assert_eq!(sample, FfmpegProgressSample::new(1_000_000));
    assert_eq!(
        parser.push_line("progress=end"),
        None,
        "取值后 out_time_ms 应被清空"
    );
}

/// `N/A`、空值与无法解析的行必须跳过，不能污染样本与体积统计。
#[test]
fn parser_skips_na_and_records_total_size() {
    let mut parser = FfmpegProgressLineParser::default();
    assert_eq!(parser.push_line("out_time_ms=N/A"), None);
    assert_eq!(parser.push_line("total_size="), None);
    assert_eq!(parser.push_line("not-a-kv-pair"), None);
    assert_eq!(
        parser.push_line("progress=end"),
        None,
        "没有可用时间不应产出样本"
    );

    assert_eq!(parser.push_line("total_size=123456"), None);
    assert_eq!(parser.push_line("out_time_ms=250000"), None);
    assert_eq!(parser.total_size_bytes(), Some(123_456));
    assert_eq!(
        parser.push_line("progress=continue"),
        Some(FfmpegProgressSample::new(250_000))
    );
}

/// 进度边界：0%/100% 各只发射一次，元数据缺时长时不产生 ETA。
#[test]
fn progress_boundaries_are_stable() {
    let total = Duration::from_secs(10);
    let mut emitter = ProgressEmitter::new(None, total, MIN_DELTA_PERCENT);

    let start = emitter
        .update(FfmpegProgressSample::new(0), Duration::from_secs(1))
        .expect("首次更新必须发射");
    assert_eq!(start.percentage(), 0.0);

    // 0% 重复上报不应再次发射（节流且无正向进展）。
    assert!(
        emitter
            .update(FfmpegProgressSample::new(0), Duration::from_secs(2))
            .is_none()
    );

    let end = emitter
        .update(
            FfmpegProgressSample::new(10_000_000),
            Duration::from_secs(10),
        )
        .expect("100% 必须发射");
    assert_eq!(end.percentage(), 100.0);
    assert_eq!(end.eta(), Some(Duration::ZERO));

    // 总时长缺失时百分比恒为 0，且不估算 ETA。
    let mut no_duration = ProgressEmitter::new(None, Duration::ZERO, MIN_DELTA_PERCENT);
    let snapshot = no_duration
        .update(FfmpegProgressSample::new(5_000_000), Duration::from_secs(1))
        .expect("首次更新必须发射");
    assert_eq!(snapshot.percentage(), 0.0);
    assert_eq!(snapshot.eta(), None);

    // should_emit 对非法输入必须拒绝，避免 NaN 污染 UI。
    let valid = ProgressSnapshot::new(50.0, Duration::ZERO, None);
    assert!(!valid.should_emit(&None, f32::NAN));
    assert!(!valid.should_emit(&None, -0.1));
}

/// ETA 用窗口速度而非全程平均：warmup 期不报，恒速下收敛到真实倍速口径。
#[test]
fn eta_uses_windowed_speed_and_warms_up() {
    let total = Duration::from_secs(100);
    let mut emitter = ProgressEmitter::new(None, total, MIN_DELTA_PERCENT);

    // 2x 倍速：每 1s 墙钟推进 2s 媒体。前 4 条窗口跨度只有 3s，处于 warmup。
    let mut last_eta = None;
    for second in 1..=4u64 {
        let snapshot = emitter
            .update(
                FfmpegProgressSample::new(second * 2_000_000),
                Duration::from_secs(second),
            )
            .expect("百分比增量达到阈值应发射");
        last_eta = snapshot.eta();
    }
    assert_eq!(last_eta, None, "warmup（窗口跨度不足 5s）不应给出 ETA");

    // 第 6s 窗口跨度达到 5s：速度 = (12-2)/(6-1) = 2x → ETA = (100-12)/2 = 44s。
    let snapshot = emitter
        .update(
            FfmpegProgressSample::new(12_000_000),
            Duration::from_secs(6),
        )
        .expect("百分比增量达到阈值应发射");
    let eta = snapshot.eta().expect("窗口成熟后应给出 ETA");
    assert!(
        (Duration::from_secs(43)..=Duration::from_secs(45)).contains(&eta),
        "2x 恒速下 ETA 应约 44s：{eta:?}"
    );
}

/// 速度变化后 ETA 随窗口滚动逐步向新速度收敛，而不是停在全程平均口径。
#[test]
fn eta_converges_after_speed_change() {
    let total = Duration::from_secs(100);
    let mut emitter = ProgressEmitter::new(None, total, MIN_DELTA_PERCENT);

    // 前 6s 为 2x 倍速（媒体时间领先到 12s），此后降为 1x：媒体时间每秒 +1s。
    let mut last = None;
    for second in 1..=6u64 {
        let _ = emitter.update(
            FfmpegProgressSample::new(second * 2_000_000),
            Duration::from_secs(second),
        );
    }
    for second in 7..=20u64 {
        // 媒体时间从 12s 起每秒 +1s：media = second + 6。
        last = emitter.update(
            FfmpegProgressSample::new((second + 6) * 1_000_000),
            Duration::from_secs(second),
        );
    }

    // 20s 时窗口 [5s, 20s] 的首点是 5s（媒体 10s，仍是 2x 段的样本）：
    // 速度 = (26-10)/(20-5) = 1.067x，ETA = (100-26)/1.067 ≈ 69.4s。
    // 全程平均则算成 26/20 = 1.3x → 56.9s，两条口径可区分。
    //
    // 注意：断言钉住窗口边界语义（恰在 5s 的样本仍属于窗口）。若把淘汰条件
    // 改成闭区间，首点会变成 6s、ETA 变 74s——那是有意的语义变更，此用例会先失败。
    let snapshot = last.expect("1x 段的百分比增量达到阈值应发射");
    let eta = snapshot.eta().expect("窗口成熟后应给出 ETA");
    assert!(
        (Duration::from_secs(68)..=Duration::from_secs(71)).contains(&eta),
        "速度降为 1x 后 ETA 应约 69s（而非全程平均的 57s）：{eta:?}"
    );
}

/// 编码近乎停顿（倍速低于下限）时保持上次 ETA，不产生除小数的极端值。
#[test]
fn eta_holds_last_value_during_stall() {
    let total = Duration::from_secs(100);
    let mut emitter = ProgressEmitter::new(None, total, MIN_DELTA_PERCENT);

    // 前 10s 为 1x 倍速：窗口成熟后速度 1.0 → ETA = (100-10)/1 = 90s。
    for second in 1..=10u64 {
        let _ = emitter.update(
            FfmpegProgressSample::new(second * 1_000_000),
            Duration::from_secs(second),
        );
    }

    // 此后 15s 只爬行 0.12s 媒体：倍速 0.12/15 = 0.008，低于 0.01 下限；
    // 百分比增量 0.12% 仍越过 0.1% 门槛，因此会走到「保持上次 ETA」的分支。
    let snapshot = emitter
        .update(
            FfmpegProgressSample::new(10_120_000),
            Duration::from_secs(25),
        )
        .expect("百分比增量达到阈值应发射");
    assert_eq!(
        snapshot.eta(),
        Some(Duration::from_secs(90)),
        "停顿期应保持上次 ETA"
    );
}

/// 窗口只统计最近 15s：陈旧的高速样本被淘汰后，ETA 不再被它们拉低。
#[test]
fn eta_window_evicts_stale_samples() {
    let total = Duration::from_secs(100);
    let mut emitter = ProgressEmitter::new(None, total, MIN_DELTA_PERCENT);

    // 前 10s 为 4x 高速段（媒体时间到 40s）。
    for second in 1..=10u64 {
        let _ = emitter.update(
            FfmpegProgressSample::new(second * 4_000_000),
            Duration::from_secs(second),
        );
    }
    // 之后降为 1x（媒体 40s 起每秒 +1s），持续到 26s：陈旧样本全部滑出窗口。
    let mut last = None;
    for second in 11..=26u64 {
        last = emitter.update(
            FfmpegProgressSample::new((second + 30) * 1_000_000),
            Duration::from_secs(second),
        );
    }

    // 26s 时窗口 [11s, 26s] 首点为 11s（媒体 41s）：速度 = (56-41)/(26-11) = 1.0，
    // ETA = (100-56)/1 = 44s。若未淘汰陈旧样本（首点 1s / 媒体 4s），
    // 速度会算成 52/25 ≈ 2.1x、ETA ≈ 21s，两者可区分。
    let snapshot = last.expect("1x 段的百分比增量达到阈值应发射");
    let eta = snapshot.eta().expect("窗口成熟后应给出 ETA");
    assert!(
        (Duration::from_secs(43)..=Duration::from_secs(45)).contains(&eta),
        "陈旧高速样本应被窗口淘汰，ETA 应约 44s：{eta:?}"
    );
}
