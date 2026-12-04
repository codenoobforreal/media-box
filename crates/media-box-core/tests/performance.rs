//! 进程内性能预算测试：约束那些会放大到外部工作量的次数与规模。
//!
//! 与 `benches/media_box_core.rs` 的分工：
//! - 基准测时间，回答「现在多快」；
//! - 本文件测次数/规模上界，回答「会不会突然变慢」。
//!
//! 硬约束：不启动 ffmpeg / ffprobe 或任何子进程。被测代码只做纯计算；
//! CRF 搜索的测量次数预算另见 `tests/crf_search.rs`。

use std::time::Duration;

use media_box_core::progress::{
    FfmpegProgressSample, MIN_DELTA_PERCENT, ProgressEmitter, ProgressSnapshot,
};
use media_box_core::scene_detect::SceneCutDetectionRecord;
use media_box_core::scene_sampler::SceneSampler;

/// 进度发射必须按最小百分比变化节流：高频上报不能线性放大 UI 刷新次数。
#[test]
fn progress_emission_is_bounded_by_min_delta() {
    let total = Duration::from_secs(600);
    let mut emitter = ProgressEmitter::new(None, total, MIN_DELTA_PERCENT);
    let mut emit_count = 0usize;

    // 每步推进 0.1s，共 6000 步：每步仅增加约 0.017%，远低于 0.1% 阈值。
    for step in 1..=6_000u64 {
        let sample = FfmpegProgressSample::new(step * 100_000);
        if emitter.update(sample, Duration::from_millis(100)).is_some() {
            emit_count += 1;
        }
    }

    // 0..100 每 0.1% 一次，加一次收尾 100%：留一格浮点余量。
    assert!(
        emit_count <= 1_001,
        "发射 {emit_count} 次，节流失效：UI 会被刷屏"
    );
    assert!(emit_count >= 1, "至少应发射一次进度");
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

/// 编码速度变化后 ETA 在半窗时间内收敛到新速度口径。
#[test]
fn eta_converges_after_speed_change() {
    let total = Duration::from_secs(100);
    let mut emitter = ProgressEmitter::new(None, total, MIN_DELTA_PERCENT);

    // 前 6s 为 2x 倍速（媒体时间领先到 12s），此后降为 1x：媒体时间每秒 +1s。
    for second in 1..=6u64 {
        let _ = emitter.update(
            FfmpegProgressSample::new(second * 2_000_000),
            Duration::from_secs(second),
        );
    }
    for second in 7..=20u64 {
        // 媒体时间从 12s 起每秒 +1s：media = second + 6。
        let _ = emitter.update(
            FfmpegProgressSample::new((second + 6) * 1_000_000),
            Duration::from_secs(second),
        );
    }

    // 20s 时窗口 [5s, 20s] 的首点是 6s（媒体 12s）：速度 = (26-12)/(20-6) = 1.0，
    // ETA = (100-26)/1 = 74s；全程平均会算成 26/20 = 1.3x → 56.9s，两者可区分。
    let snapshot = emitter
        .update(
            FfmpegProgressSample::new(26_000_000),
            Duration::from_secs(20),
        )
        .expect("百分比增量达到阈值应发射");
    let eta = snapshot.eta().expect("窗口成熟后应给出 ETA");
    assert!(
        (Duration::from_secs(72)..=Duration::from_secs(76)).contains(&eta),
        "1x 持续 14s 后 ETA 应约 74s：{eta:?}"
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

    // 此后 15s 只爬行 0.2s 媒体（倍速 0.013 < 0.05）：保持 90s，不显示极端值。
    let snapshot = emitter
        .update(
            FfmpegProgressSample::new(10_200_000),
            Duration::from_secs(25),
        )
        .expect("百分比增量达到阈值应发射");
    assert_eq!(
        snapshot.eta(),
        Some(Duration::from_secs(90)),
        "停顿期应保持上次 ETA"
    );
}

/// 大量有效场景时只取少量样本：每个样本都意味着一次编码 + 一次 VMAF。
#[test]
fn scene_sampling_bounds_the_search_workload() {
    // 每 3.6s 一个切点、总时长 7200s：场景时长 3.6s 超过 2s 下限，
    // 因此走到「过滤 → 排序 → 取 3」的高成本路径，而不是空场景回退。
    let records: Vec<SceneCutDetectionRecord> = (0..2_000)
        .map(|index| {
            SceneCutDetectionRecord::new(
                0.1 + f64::from(index % 80) / 100.0,
                f64::from(index) * 3.6,
            )
        })
        .collect();
    let total = Duration::from_secs(7_200);

    let samples = SceneSampler::default().plan_samples(&records, total);

    assert!(!samples.is_empty(), "长视频应有采样点");
    // 锁定高成本路径：回退采样固定取 20s 窗口，场景规划则受场景长度约束。
    assert!(
        samples
            .iter()
            .all(|sample| sample.duration() < Duration::from_secs(20)),
        "样本均取自场景规划，而非回退采样：{samples:?}"
    );
    assert!(
        samples.len() <= 3,
        "规划了 {} 个样本，搜索成本失控",
        samples.len()
    );
    assert!(
        samples
            .iter()
            .all(|sample| sample.duration() <= Duration::from_secs(20)),
        "存在超过 20s 的样本：{samples:?}"
    );
    assert!(
        samples
            .iter()
            .all(|sample| sample.start() + sample.duration() <= total),
        "样本越出视频边界：{samples:?}"
    );
}
