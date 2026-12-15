//! 进程内性能预算测试：约束那些会放大到外部工作量、或退化成超线性复杂度的
//! 次数与规模。
//!
//! 与 `benches/media_box_core.rs` 的分工：
//! - 基准测时间，回答「现在多快」；
//! - 本文件测次数/规模上界，回答「会不会突然变慢」。
//!
//! 硬约束：不启动 ffmpeg / ffprobe 或任何子进程。被测代码只做纯计算；
//! CRF 搜索的测量次数预算另见 `tests/crf_search.rs`。

use std::collections::hash_map::DefaultHasher;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use media_box_core::output_path::OutputNames;
use media_box_core::progress::{FfmpegProgressSample, MIN_DELTA_PERCENT, ProgressEmitter};
use media_box_core::scene_detect::SceneCutDetectionRecord;
use media_box_core::scene_sampler::SceneSampler;

/// 进度发射必须按最小百分比变化节流：高频上报不能线性放大 UI 刷新次数。
#[test]
fn progress_emission_is_bounded_by_min_delta() {
    let total = Duration::from_secs(600);
    let mut emitter = ProgressEmitter::new(None, total, MIN_DELTA_PERCENT);
    let mut emit_count = 0usize;

    // 每步推进 0.1s 媒体、墙钟同步推进 0.1s（窗口会正常淘汰旧样本）：
    // 每步仅增加约 0.017%，远低于 0.1% 阈值。
    for step in 1..=6_000u64 {
        let sample = FfmpegProgressSample::new(step * 100_000);
        if emitter
            .update(sample, Duration::from_millis(step * 100))
            .is_some()
        {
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

    let samples = SceneSampler::default()
        .samples(total, || Ok(records.clone()))
        .expect("采样不应失败");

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

/// 只统计哈希次数的 `BuildHasher`：每次查表/插入都会构建一个 hasher。
struct CountingBuildHasher(Arc<AtomicUsize>);

impl BuildHasher for CountingBuildHasher {
    type Hasher = DefaultHasher;

    fn build_hasher(&self) -> Self::Hasher {
        self.0.fetch_add(1, Ordering::Relaxed);
        DefaultHasher::new()
    }
}

/// 同名输出预留必须是线性的：每个文件只做常数次哈希。
///
/// 逐个从 `-1` 重扫的实现在 N 个同名文件时要插入 N²/2 次；这里用计数哈希器
/// 把「探测次数」变成确定性断言，不依赖墙钟。
#[test]
fn output_name_reservation_stays_linear() {
    const FILES: usize = 2_000;

    let hashes = Arc::new(AtomicUsize::new(0));
    let mut names = OutputNames::with_hasher(CountingBuildHasher(Arc::clone(&hashes)));
    let desired = Path::new("out/photo.webp");

    let mut last = PathBuf::new();
    for _ in 0..FILES {
        last = names.reserve(desired);
    }

    assert_eq!(
        last,
        PathBuf::from("out/photo-1999.webp"),
        "同名文件的编号应连续"
    );

    let count = hashes.load(Ordering::Relaxed);
    assert!(
        count <= FILES * 6,
        "预留 {FILES} 个同名输出做了 {count} 次哈希，复杂度可能退化"
    );
}
