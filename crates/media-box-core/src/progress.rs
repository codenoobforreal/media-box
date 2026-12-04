//! 解析 ffmpeg -progress 输出，计算百分比与 ETA，并按最小变化量节流。

use std::collections::VecDeque;
use std::time::Duration;

/// 进度百分比的最小变化量；低于它的更新不发射，避免刷屏。
pub const MIN_DELTA_PERCENT: f32 = 0.1;

/// ETA 速度统计窗口：只用最近这段墙钟时间内的样本估编码倍速。
/// 场景复杂度变化约半窗（7~8s）即反映到 ETA；全程平均则要数分钟才收敛。
const ETA_SPEED_WINDOW: Duration = Duration::from_secs(15);

/// 窗口首尾样本的最小时间跨度：不足时不估 ETA（起步 warmup，防速度噪声放大）。
const ETA_MIN_SPAN: Duration = Duration::from_secs(5);

/// 编码倍速下限：低于它视为编码停顿，保持上次 ETA，防除小数产生极端值。
/// 取 0.01（慢于 100x 实时）而非 0.05——4K AV1 在弱机器上可能落到 0.03~0.05x，
/// 阈值过高会让真实慢编码的 ETA 长期冻结在旧值。
const ETA_MIN_SPEED: f32 = 0.01;

/// ETA 显示上限：`dd:hh:mm:ss` 的天数是两位，超过 99 天会让进度行多出一位、
/// 破坏对齐。正常发射路径下百分比粒度已间接限制 ETA 量级，这里是防御性兜底
/// （如调用方把最小变化量调得极小时）。
const MAX_ETA: Duration = Duration::from_hours(99 * 24);

/// 一次进度快照：完成百分比、已用时间与预计剩余时间。
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct ProgressSnapshot {
    percentage: f32,
    elapsed: Duration,
    eta: Option<Duration>,
}

impl ProgressSnapshot {
    /// 构造进度快照。
    pub fn new(percentage: f32, elapsed: Duration, eta: Option<Duration>) -> Self {
        Self {
            percentage,
            elapsed,
            eta,
        }
    }

    /// 相对上一帧的变化是否达到发射阈值。
    ///
    /// 首次更新、百分比越过 0 / 100 边界时总是发射；非法值一律不发射。
    pub fn should_emit(&self, previous: &Option<Self>, min_delta_percentage: f32) -> bool {
        if !self.percentage.is_finite()
            || !min_delta_percentage.is_finite()
            || min_delta_percentage < 0.0
        {
            return false;
        }

        let Some(previous) = previous else {
            return true; // 第一次更新必须允许
        };

        let current_percentage = self.percentage.clamp(0.0, 100.0);
        let prev_percentage = previous.percentage.clamp(0.0, 100.0);

        if current_percentage <= 0.0 {
            return prev_percentage > 0.0;
        }

        if current_percentage >= 100.0 {
            return prev_percentage < 100.0;
        }

        current_percentage > prev_percentage
            && (current_percentage - prev_percentage) >= min_delta_percentage
    }

    /// 完成百分比（0.0~100.0）。
    pub fn percentage(&self) -> f32 {
        self.percentage
    }

    /// 已用时间。
    pub fn elapsed(&self) -> Duration {
        self.elapsed
    }

    /// 预计剩余时间，无法估算时为 None。
    pub fn eta(&self) -> Option<Duration> {
        self.eta
    }
}

/// 进度发射器：按最小变化量节流，并用滑动窗口速度估计 ETA。
///
/// 窗口速度只看最近 [`ETA_SPEED_WINDOW`]，场景复杂度变化后 ETA 会在一个窗口内
/// 收敛到新速度，而不是被全程平均拖住。
///
/// 因为持有窗口样本与上次 ETA，本类型不再 `Copy`；每次编码新建一个，无跨文件状态。
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ProgressEmitter {
    last_emitted: Option<ProgressSnapshot>,
    total_duration: Duration,
    min_delta_percent: f32,
    /// 最近一个窗口内的 `(已用, out_time)` 样本，用于估计当前编码倍速。
    recent: VecDeque<(Duration, Duration)>,
    /// 上一次估出的 ETA：warmup 与停顿期保持，避免显示在 None 与数值间闪烁。
    last_eta: Option<Duration>,
}

impl ProgressEmitter {
    /// 构造发射器；`last_emitted` 用于延续上一次已发射的进度。
    pub fn new(
        last_emitted: Option<ProgressSnapshot>,
        total_duration: Duration,
        min_delta_percent: f32,
    ) -> Self {
        Self {
            last_emitted,
            total_duration,
            min_delta_percent,
            recent: VecDeque::new(),
            last_eta: None,
        }
    }

    /// 用最新样本更新并返回需要发射的快照；无需发射时返回 None。
    pub fn update(
        &mut self,
        sample: FfmpegProgressSample,
        elapsed: Duration,
    ) -> Option<ProgressSnapshot> {
        // 百分比只算一次：发射判据与 ETA 的 100% 短路共用同一结果。
        let percentage = sample.percentage(self.total_duration);
        let eta = self.estimate_eta(elapsed, sample.out_time_duration(), percentage);
        let snapshot = ProgressSnapshot::new(percentage, elapsed, eta);

        if snapshot.should_emit(&self.last_emitted, self.min_delta_percent) {
            self.last_emitted = Some(snapshot);
            Some(snapshot)
        } else {
            None
        }
    }

    /// 用窗口内首尾样本估当前编码倍速，折算剩余时间。
    ///
    /// warmup（窗口跨度不足）与编码停顿（速度低于下限）沿用上次结果，
    /// 避免 ETA 在 None 与极端值之间反复横跳。
    fn estimate_eta(
        &mut self,
        elapsed: Duration,
        out_time: Duration,
        percentage: f32,
    ) -> Option<Duration> {
        self.recent.push_back((elapsed, out_time));
        let window_start = elapsed.saturating_sub(ETA_SPEED_WINDOW);
        while self
            .recent
            .front()
            .is_some_and(|&(front_elapsed, _)| front_elapsed < window_start)
        {
            self.recent.pop_front();
        }

        // 总时长未知：无法折算剩余时间。
        if self.total_duration.is_zero() {
            return None;
        }

        // 已到 100%：直接归零，不依赖速度估计。
        if percentage >= 100.0 {
            self.last_eta = Some(Duration::ZERO);
            return Some(Duration::ZERO);
        }

        let Some(&(first_elapsed, first_out_time)) = self.recent.front() else {
            return self.last_eta;
        };
        let span = elapsed.saturating_sub(first_elapsed);
        if span < ETA_MIN_SPAN {
            return self.last_eta;
        }

        let speed = out_time
            .saturating_sub(first_out_time)
            .div_duration_f32(span);
        if !speed.is_finite() || speed < ETA_MIN_SPEED {
            // 编码停顿或样本异常：保持上次 ETA，避免除小数产生极端值。
            return self.last_eta;
        }

        let eta = self
            .total_duration
            .saturating_sub(out_time)
            .div_f32(speed)
            .min(MAX_ETA);
        self.last_eta = Some(eta);
        Some(eta)
    }
}

/// 增量解析 ffmpeg -progress 输出的解析器，在遇到 progress 行时产出样本。
#[derive(Debug, Default)]
pub struct FfmpegProgressLineParser {
    out_time_ms: Option<u64>,
    total_size_bytes: Option<u64>,
}

impl FfmpegProgressLineParser {
    /// 喂入一行；返回 Some 表示该行结束了一条进度样本。
    pub fn push_line(&mut self, line: &str) -> Option<FfmpegProgressSample> {
        let trim_line = line.trim();

        if trim_line.is_empty() {
            return None;
        }

        let (key, value) = match trim_line.split_once('=') {
            Some((k, v)) => (k.trim(), v.trim()),
            None => return None,
        };

        if value.is_empty() || value == "N/A" {
            return None;
        }

        match key {
            "total_size" => {
                if let Ok(v) = value.parse::<u64>() {
                    self.total_size_bytes = Some(v);
                }
                None
            }
            "out_time_ms" => {
                if let Ok(v) = value.parse::<u64>() {
                    self.out_time_ms = Some(v);
                }
                None
            }
            "progress" => {
                let out_time_ms = self.out_time_ms.take();
                out_time_ms.map(FfmpegProgressSample::new)
            }
            _ => None,
        }
    }

    /// 最近一次读到的 `total_size`（字节）。
    pub fn total_size_bytes(&self) -> Option<u64> {
        self.total_size_bytes
    }
}

/// 一条 ffmpeg 进度样本，内部把外部的 `out_time_ms` 按微秒解释。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FfmpegProgressSample {
    /// 外部 ffmpeg 的 key 是 `out_time_ms`，但取值实际按微秒解释，这里保持同一口径。
    out_time_us: u64,
}

impl FfmpegProgressSample {
    /// 由已换算的微秒时间构造样本。
    pub fn new(out_time_us: u64) -> Self {
        Self { out_time_us }
    }

    /// 完成百分比；`total_duration` 为 0 时返回 0.0。
    pub fn percentage(&self, total_duration: Duration) -> f32 {
        if total_duration.is_zero() {
            return 0.0;
        }

        let ratio = self.out_time_duration().div_duration_f32(total_duration);
        let p = ratio * 100.0;

        if p.is_finite() {
            p.clamp(0.0, 100.0)
        } else {
            debug_assert!(false, "进度百分比为无穷大或 NaN");
            0.0
        }
    }

    /// 媒体时间轴上已编码的时长（`out_time_us` 的微秒换算）。
    fn out_time_duration(self) -> Duration {
        Duration::from_micros(self.out_time_us)
    }
}
