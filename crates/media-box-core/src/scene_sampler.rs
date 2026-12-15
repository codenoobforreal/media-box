//! 场景采样：由场景切点规划用于 CRF 搜索的样本区间。

use crate::interrupter::Cancelled;
use crate::scene_detect::SceneCutDetectionRecord;
use anyhow::Result;
use std::cmp;
use std::time::Duration;

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
struct SceneTimeSpan {
    start_time: Duration,
    end_time: Duration,
}

impl SceneTimeSpan {
    fn duration(&self) -> Duration {
        self.end_time.saturating_sub(self.start_time)
    }
}

/// 一个用于搜索的样本区间：起点与时长。
#[derive(Debug, Default, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
pub struct SceneSample {
    start: Duration,
    duration: Duration,
}

impl SceneSample {
    /// 构造样本区间。
    pub fn new(start: Duration, duration: Duration) -> Self {
        Self { start, duration }
    }

    /// 样本起点。
    pub fn start(self) -> Duration {
        self.start
    }

    /// 样本时长。
    pub fn duration(self) -> Duration {
        self.duration
    }
}

/// 场景样本规划器：由切点生成至多 `maximum_sample_count` 个样本，并提供固定比例回退。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneSampler {
    minimum_scene_duration: Duration,
    edge_exclusion_ratio: f64,
    scene_cut_merge_gap_seconds: f64,
    maximum_sample_duration: Duration,
    maximum_sample_count: u8,
}

impl Default for SceneSampler {
    fn default() -> Self {
        Self {
            minimum_scene_duration: Duration::from_secs_f64(2.0),
            edge_exclusion_ratio: 0.05,
            scene_cut_merge_gap_seconds: 1.0,
            maximum_sample_duration: Duration::from_secs_f64(20.0),
            maximum_sample_count: 3,
        }
    }
}

impl SceneSampler {
    /// 执行一次场景采样：校验配置、按总时长决定是否需要场景检测、经 `detect`
    /// 取得切点后规划样本；检测失败（非取消）退化为固定比例采样。
    ///
    /// `detect` 只在需要场景检测时调用：生产为 ffmpeg scdet 探测器，
    /// 测试可注入合成切点或失败探测。
    ///
    /// # Errors
    ///
    /// 用户取消（错误链含 [`Cancelled`]）时原样上抛；其余检测失败静默回退。
    pub fn samples(
        &self,
        total_video_duration: Duration,
        detect: impl FnOnce() -> Result<Vec<SceneCutDetectionRecord>>,
    ) -> Result<Vec<SceneSample>> {
        if !self.needs_scene_detection(total_video_duration) {
            return Ok(self.fallback_samples(total_video_duration));
        }

        match detect() {
            Ok(records) => Ok(self.plan_samples(&records, total_video_duration)),
            Err(error) if Cancelled::is_in(&error) => Err(error),
            Err(_) => Ok(self.fallback_samples(total_video_duration)),
        }
    }

    /// 是否需要先做场景检测（短视频直接走固定比例回退）。
    fn needs_scene_detection(&self, total_video_duration: Duration) -> bool {
        total_video_duration > self.short_video_threshold()
    }

    /// 无可用场景时的固定比例回退采样。
    fn fallback_samples(&self, total_video_duration: Duration) -> Vec<SceneSample> {
        if total_video_duration <= self.short_video_threshold() {
            self.single_fallback_sample(total_video_duration)
        } else {
            self.multi_fallback_samples(total_video_duration)
        }
    }

    /// 由切点规划样本：合并密集切点、按最长场景取样，无可用场景时回退固定比例。
    fn plan_samples(
        &self,
        records: &[SceneCutDetectionRecord],
        total_video_duration: Duration,
    ) -> Vec<SceneSample> {
        let merged = self.merge_close_scene_cuts(records);
        if merged.is_empty() {
            return self.multi_fallback_samples(total_video_duration);
        }

        let spans = Self::convert_scene_cuts_to_time_spans(&merged, total_video_duration);
        let mut filtered = self.filter_by_duration_and_edge_exclusion(&spans, total_video_duration);
        if filtered.is_empty() {
            return self.multi_fallback_samples(total_video_duration);
        }

        filtered.sort_by_key(|span| cmp::Reverse(span.duration()));
        let take = usize::from(self.maximum_sample_count).min(filtered.len());

        self.extract_samples_from_time_spans(&filtered[..take])
    }

    /// 默认配置的常量保证分母为正（`1 - 0.05 × 4 = 0.8`），不存在除零前提。
    fn short_video_threshold(&self) -> Duration {
        let tail_bound_constraint =
            1.0 - self.edge_exclusion_ratio * (f64::from(self.maximum_sample_count) + 1.0);

        (self
            .maximum_sample_duration
            .mul_f64(f64::from(self.maximum_sample_count) + 1.0))
        .div_f64(tail_bound_constraint)
    }

    fn single_fallback_sample(&self, total_video_duration: Duration) -> Vec<SceneSample> {
        // 元数据缺 duration 时 total 为 0：没有可采样的内容，直接空表，
        // 避免 crf_probe 对 `-t 0` 反复编码失败刷警告。
        if total_video_duration.is_zero() {
            return Vec::new();
        }

        // 短视频不足一个采样窗口时取整段，且永不越过 0。
        let sample_duration = self.maximum_sample_duration.min(total_video_duration);
        let start_time = total_video_duration.saturating_sub(sample_duration) / 2;

        vec![SceneSample::new(start_time, sample_duration)]
    }

    fn multi_fallback_samples(&self, total_video_duration: Duration) -> Vec<SceneSample> {
        let count = self.maximum_sample_count;
        let denominator = f64::from(count) + 1.0;
        let maximum_allowed_start_time =
            total_video_duration.mul_f64(1.0 - self.edge_exclusion_ratio);

        (1..=count)
            .filter_map(|step| {
                let start = total_video_duration
                    .mul_f64(f64::from(step) / denominator)
                    .min(maximum_allowed_start_time);
                let remaining = total_video_duration.saturating_sub(start);

                (!remaining.is_zero())
                    .then(|| SceneSample::new(start, self.maximum_sample_duration.min(remaining)))
            })
            .collect()
    }

    fn merge_close_scene_cuts(
        &self,
        records: &[SceneCutDetectionRecord],
    ) -> Vec<SceneCutDetectionRecord> {
        if records.is_empty() {
            return Vec::new();
        }

        // 前提：records 按时间升序（scdet 按帧序输出）；乱序输入的合并结果未定义。
        let mut merged_records = Vec::new();
        let mut current_best_record = records[0];

        for window in records.windows(2) {
            let previous_record = window[0];
            let current_record = window[1];

            if current_record.scene_change_time_seconds()
                - previous_record.scene_change_time_seconds()
                < self.scene_cut_merge_gap_seconds
            {
                if current_record.scene_change_score() > current_best_record.scene_change_score() {
                    current_best_record = current_record;
                }
            } else {
                merged_records.push(current_best_record);
                current_best_record = current_record;
            }
        }
        merged_records.push(current_best_record);
        merged_records
    }

    fn convert_scene_cuts_to_time_spans(
        records: &[SceneCutDetectionRecord],
        total_video_duration: Duration,
    ) -> Vec<SceneTimeSpan> {
        let cut_time = |record: &SceneCutDetectionRecord| {
            Duration::try_from_secs_f64(record.scene_change_time_seconds())
                .unwrap_or(Duration::ZERO)
                .min(total_video_duration)
        };

        let mut time_spans = Vec::with_capacity(records.len() + 1);

        time_spans.push(SceneTimeSpan {
            start_time: Duration::ZERO,
            end_time: cut_time(&records[0]),
        });

        for window in records.windows(2) {
            time_spans.push(SceneTimeSpan {
                start_time: cut_time(&window[0]),
                end_time: cut_time(&window[1]),
            });
        }

        if let Some(last_record) = records.last() {
            time_spans.push(SceneTimeSpan {
                start_time: cut_time(last_record),
                end_time: total_video_duration,
            });
        }

        time_spans
    }

    fn filter_by_duration_and_edge_exclusion(
        &self,
        time_spans: &[SceneTimeSpan],
        total_video_duration: Duration,
    ) -> Vec<SceneTimeSpan> {
        let minimum_allowed_start_time = total_video_duration.mul_f64(self.edge_exclusion_ratio);
        let maximum_allowed_end_time =
            total_video_duration.mul_f64(1.0 - self.edge_exclusion_ratio);

        time_spans
            .iter()
            .filter(|span| {
                span.duration() > self.minimum_scene_duration
                    && span.start_time >= minimum_allowed_start_time
                    && span.end_time <= maximum_allowed_end_time
            })
            .copied()
            .collect()
    }

    fn extract_samples_from_time_spans(&self, time_spans: &[SceneTimeSpan]) -> Vec<SceneSample> {
        time_spans
            .iter()
            .map(|time_span| {
                let scene_duration = time_span.duration();
                let duration = self.maximum_sample_duration.min(scene_duration);

                SceneSample::new(
                    time_span.start_time
                        + scene_duration
                            .checked_sub(duration)
                            .expect("duration 取两者的较小值，scene_duration 不会更短")
                            / 2,
                    duration,
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(time: f64) -> SceneCutDetectionRecord {
        SceneCutDetectionRecord::new(0.5, time)
    }

    #[test]
    fn default_sampler_configuration_keeps_threshold_denominator_positive() {
        let sampler = SceneSampler::default();
        let first_fallback_ratio = 1.0 / (f64::from(sampler.maximum_sample_count) + 1.0);
        assert!(
            sampler.edge_exclusion_ratio < 0.5
                && sampler.edge_exclusion_ratio < first_fallback_ratio,
            "默认配置必须保证短片段阈值分母为正"
        );
        assert!(sampler.short_video_threshold() > Duration::ZERO);
    }

    #[test]
    fn every_sample_fits_inside_the_video() {
        // 短视频：曾经在 total/2 - max/2 处下溢 panic。
        let short = SceneSampler::default()
            .samples(Duration::from_secs(5), || Ok(Vec::new()))
            .expect("短视频采样不应失败");
        assert!(!short.is_empty(), "短视频应至少产出一个样本");
        assert!(
            short
                .iter()
                .all(|sample| sample.start() + sample.duration() <= Duration::from_secs(5))
        );

        // 切点晚于总时长（duration 被截断到整秒）：不能 panic，也不能越界。
        let total = Duration::from_secs(60);
        let beyond = SceneSampler::default()
            .samples(total, || Ok(vec![record(60.5)]))
            .expect("采样不应失败");
        assert!(
            beyond
                .iter()
                .all(|sample| sample.start() + sample.duration() <= total)
        );
    }

    #[test]
    fn prefers_the_longest_interior_scenes() {
        // 总时长 300s 超过短片段阈值，才会调用探测器并按切点规划。
        let total = Duration::from_secs(300);
        let samples = SceneSampler::default()
            .samples(total, || {
                Ok(vec![record(50.0), record(100.0), record(250.0)])
            })
            .expect("采样不应失败");

        assert_eq!(samples.len(), 2, "应采到两个有效内景：{samples:?}");
        assert!(
            samples
                .iter()
                .all(|sample| sample.start() + sample.duration() <= total)
        );
        // 最长场景 [100, 250]（150s）取中点，样本 20s：100 + (150-20)/2 = 165s。
        // 首尾被 5% 排除（[0,15]、[285,300]）的片段不会产生样本，因此首样本必来自该场景。
        assert_eq!(samples[0].start(), Duration::from_secs(165), "{samples:?}");
        assert_eq!(samples[0].duration(), Duration::from_secs(20));
    }

    #[test]
    fn short_video_does_not_invoke_detection() {
        let called = std::cell::Cell::new(false);
        let samples = SceneSampler::default()
            .samples(Duration::from_secs(5), || {
                called.set(true);
                Ok(Vec::new())
            })
            .expect("短视频采样不应失败");

        assert!(!called.get(), "短视频不应触发场景检测");
        assert_eq!(samples.len(), 1, "短视频应取单个中点样本");
    }

    #[test]
    fn detection_failure_falls_back_to_fixed_sampling() {
        let total = Duration::from_secs(600);
        let sampler = SceneSampler::default();

        let failed = sampler
            .samples(total, || Err(anyhow::anyhow!("scdet 探测失败")))
            .expect("非取消的检测失败应回退而不是报错");
        let no_cuts = sampler
            .samples(total, || Ok(Vec::new()))
            .expect("无切点应回退固定比例采样");

        assert!(!failed.is_empty(), "回退应产出样本");
        assert_eq!(failed, no_cuts, "检测失败应与无切点走同一回退采样");
    }

    #[test]
    fn cancellation_from_detection_propagates() {
        let error = SceneSampler::default()
            .samples(Duration::from_secs(600), || {
                Err(anyhow::Error::new(Cancelled))
            })
            .expect_err("取消必须向上传播");

        assert!(Cancelled::is_in(&error));
    }

    /// 任意时长下样本都不越界、不重叠、不超过 3 个：长片与短片走同一条契约。
    #[test]
    fn sample_bounds_hold_for_any_duration() {
        let sampler = SceneSampler::default();

        for seconds in [1.0_f64, 5.0, 60.0, 100.0, 101.0, 3_600.0, 10_800.0] {
            let total = Duration::from_secs_f64(seconds);

            // 无切点：固定比例回退。短视频应退化为单个中点样本，
            // 否则 20s 窗口在 1s 素材上会产出三个几乎相同的重叠样本。
            let fallback = sampler
                .samples(total, || Ok(Vec::new()))
                .expect("回退采样不应失败");
            assert_bounds(&fallback, total, seconds);
            if seconds <= 100.0 {
                assert_eq!(
                    fallback.len(),
                    1,
                    "{seconds}s 短视频应只取一个中点样本：{fallback:?}"
                );
            }

            // 传入切点时：短视频不会调用探测器，长视频按切点规划。
            let cuts: Vec<SceneCutDetectionRecord> = (0..50)
                .map(|index| record(seconds * f64::from(index) / 51.0))
                .collect();
            let planned = sampler.samples(total, || Ok(cuts)).expect("采样不应失败");
            assert_bounds(&planned, total, seconds);
        }
    }

    fn assert_bounds(samples: &[SceneSample], total: Duration, seconds: f64) {
        assert!(!samples.is_empty(), "{seconds}s 视频应至少产出一个样本");
        assert!(
            samples.len() <= 3,
            "{seconds}s 视频样本过多：{}",
            samples.len()
        );

        for sample in samples {
            assert!(
                sample.duration() > Duration::ZERO,
                "{seconds}s 存在空样本：{sample:?}"
            );
            assert!(
                sample.start() + sample.duration() <= total,
                "{seconds}s 样本越界：{sample:?}"
            );
        }

        let mut ordered = samples.to_vec();
        ordered.sort_by_key(|sample| sample.start());
        for pair in ordered.windows(2) {
            assert!(
                pair[0].start() + pair[0].duration() <= pair[1].start(),
                "{seconds}s 样本重叠：{pair:?}"
            );
        }
    }
}
