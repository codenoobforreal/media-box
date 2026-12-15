//! CRF 搜索会话：在单调曲线上用「二分 + 割线」混合逼近目标 VMAF，
//! 并统一负责口径标注、全规格告警与结论事实。

use crate::interrupter::Cancelled;
use crate::resolution::Resolution;
use crate::value::{ConstantRateFactor, VmafScore};
use anyhow::Result;
use std::fmt;

/// 搜索最多迭代的轮次。
///
/// 这是一道兜底：区间每轮至少收缩一格（0.25），且通常直接减半，
/// 从 30 宽收到 0.5 只需要 6 轮左右。正常曲线走不到这里，只有非单调/阶跃的
/// 病态曲线才可能用满。
const MAX_SEARCH_ROUNDS: u8 = 12;

/// 只向上放宽、不向下放宽——「画质略好于目标」可接受，「略差于目标」不可接受。
const TARGET_SCORE_TOLERANCE: f64 = 1.0;

/// 区间宽度收缩到这个量级时停止：网格步长是 0.25，再分下去已无意义。
const MIN_SEARCH_SPAN: f64 = 0.5;

/// CRF 搜索的初始区间与当前区间。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrfRange {
    low: ConstantRateFactor,
    high: ConstantRateFactor,
}

impl CrfRange {
    /// 由上下界构造区间。
    pub fn new(low: ConstantRateFactor, high: ConstantRateFactor) -> Self {
        Self { low, high }
    }

    /// 下界（画质更好的一侧）。
    pub fn low(self) -> ConstantRateFactor {
        self.low
    }

    /// 上界（压缩率更高的一侧）。
    pub fn high(self) -> ConstantRateFactor {
        self.high
    }
}

/// 按输出**显示**像素数给出建议区间；变形 SAR 素材按显示面积分档，
/// 避免 1440x1080 + SAR 4:3 被当成 1080p 以下而选到过于保守的区间。
///
/// 同时是 CRF 区间分档的唯一入口：`Resolution` 不参与分档，
/// 调用方从输出规格取显示像素即可。
pub fn suggest_crf_range_by_pixels(pixels: u32) -> CrfRange {
    let (low, high) = match pixels {
        pixels if pixels >= Resolution::Uhd.pixels() => (24.0, 55.0),
        pixels if pixels >= Resolution::Qhd.pixels() => (22.0, 52.0),
        pixels if pixels >= Resolution::Fhd.pixels() => (20.0, 50.0),
        pixels if pixels >= Resolution::Hd.pixels() => (18.0, 45.0),
        _ => (16.0, 40.0),
    };

    CrfRange::new(
        ConstantRateFactor::snapped_clamped(low),
        ConstantRateFactor::snapped_clamped(high),
    )
}

/// 测量某个 CRF 的 VMAF 分数。
///
/// 两个口径都是必填方法：搜索只用同规格，全规格在搜索结束后由会话调用一次。
/// `Ok(None)` 表示本次测量失败但可以继续，`Err` 表示必须中止（例如用户取消）。
pub trait SampleMeasurer {
    /// 测量同规格分数。
    ///
    /// # Errors
    ///
    /// 取消或不可恢复的测量错误原样上抛，由调用方决定是中止还是降级。
    fn measure(&mut self, crf: ConstantRateFactor) -> Result<Option<f64>>;

    /// 测量全规格分数（只在双口径搜索结束后调用一次）。
    ///
    /// # Errors
    ///
    /// 取消或不可恢复的测量错误原样上抛。
    fn measure_full_spec(&mut self, crf: ConstantRateFactor) -> Result<Option<f64>>;
}

/// 一轮测量的性质：区间端点探测，还是区间内的迭代候选。
#[expect(
    clippy::exhaustive_enums,
    reason = "端点/迭代是状态机的封闭概念，新增性质应强制 Journal 渲染处同步更新"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundKind {
    /// 首轮端点探测（初始区间的下界 / 上界）。
    Endpoint,
    /// 区间内的迭代候选（二分 + 割线混合）。
    Iterative,
}

/// 一轮测量的完整上下文：轮次、候选 CRF、同规格分数、测量时的区间、性质与口径。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoundRecord {
    /// 轮次编号，从 1 开始。
    pub round: u8,
    /// 本轮测量的 CRF。
    pub crf: ConstantRateFactor,
    /// 本轮的同规格 VMAF 中位数。
    pub score: f64,
    /// 测量时的搜索区间。
    pub range: CrfRange,
    /// 端点探测还是迭代候选。
    pub kind: RoundKind,
    /// 是否双口径（发生了降规格或降帧）：渲染方据此标注「同规格」还是「VMAF」。
    pub dual_spec: bool,
}

/// 搜索过程的日志接收方：每轮测量与关键决策都会回调。
pub trait SearchJournal {
    /// 记录一轮测量结果（含轮次、候选、分数、当时区间、端点/迭代性质与口径）。
    fn round(&mut self, record: RoundRecord);
    /// 记录一条过程说明。
    fn note(&mut self, message: &str);
    /// 记录一条不中断搜索的警告。
    fn warning(&mut self, message: &str);
}

/// 下界保底的成因。
#[expect(
    clippy::exhaustive_enums,
    reason = "保底成因集合封闭，新增成因应强制文案渲染同步更新"
)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FloorCause {
    /// 下界分数无法测得。
    LowUnmeasurable,
    /// 上界分数无法测得，退回下界。
    HighUnmeasurable,
    /// 下界分数本身已低于目标。
    BelowTarget {
        /// 下界的同规格分数。
        score: f64,
        /// 目标 VMAF。
        target: f64,
    },
}

/// 选定 CRF 的确定依据：结构化语义 + 展示文案（`Display`）。
///
/// 调用方按变体判断语义，文案只用于终端展示；不再从字符串反推结论。
#[expect(
    clippy::exhaustive_enums,
    reason = "依据集合与搜索退出点一一对应，新增退出点应强制展示与判定同步更新"
)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SearchBasis {
    /// 下界保底：下界/上界无法测得，或下界本身未达目标。
    LowerBoundFloor {
        /// 保底成因。
        cause: FloorCause,
    },
    /// 上界直采：上界已满足目标，采用最高压缩率 CRF。
    UpperBoundDirect {
        /// 上界的同规格分数。
        score: f64,
        /// 目标 VMAF。
        target: f64,
    },
    /// 搜索过程中测量失败，退回当前下界。
    MeasurementFailedFallback,
    /// 搜索命中目标质量区间或区间收敛，选定 CRF 的同规格分数达标。
    TargetMet {
        /// 选定 CRF 的同规格分数。
        score: f64,
        /// 目标 VMAF。
        target: f64,
    },
    /// 选定 CRF 没有可用的同规格分数（仅用于无分数兜底）。
    TargetOnly {
        /// 目标 VMAF。
        target: f64,
    },
}

impl fmt::Display for SearchBasis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LowerBoundFloor { cause } => match cause {
                FloorCause::LowUnmeasurable => write!(f, "下界保底：下界 VMAF 无法测得"),
                FloorCause::HighUnmeasurable => write!(f, "下界保底：上界 VMAF 无法测得"),
                FloorCause::BelowTarget { score, target } => {
                    write!(f, "下界保底：同规格 {score:.2} < 目标 {target}")
                }
            },
            Self::UpperBoundDirect { score, target } => {
                write!(f, "上界直采：同规格 {score:.2} ≥ 目标 {target}")
            }
            Self::MeasurementFailedFallback => write!(f, "搜索中测量失败，退回下界"),
            Self::TargetMet { score, target } => {
                write!(f, "同规格 {score:.2} ≥ 目标 {target}")
            }
            Self::TargetOnly { target } => write!(f, "目标 VMAF {target}"),
        }
    }
}

/// 搜索结论：选定 CRF、结构化事实与一句话依据。
#[derive(Debug, Clone, PartialEq)]
pub struct CrfSearchOutcome {
    /// 最终选定的 CRF。
    pub crf: ConstantRateFactor,
    /// 目标 VMAF。
    pub target: VmafScore,
    /// 选定 CRF 的同规格分数；测量链路不可用时为 `None`。
    pub same_spec_score: Option<f64>,
    /// 搜索结束后测得的全规格分数；单口径或未测到时为 `None`。
    pub full_spec_score: Option<f64>,
    /// 确定该 CRF 的依据。
    pub basis: SearchBasis,
}

impl CrfSearchOutcome {
    /// 选定 CRF 的同规格分数是否达到目标 VMAF。
    ///
    /// 没有同规格分数（测量不可用）视为未达标。
    pub fn target_met(&self) -> bool {
        self.same_spec_score
            .is_some_and(|score| score >= self.target.as_f64())
    }
}

/// CRF 搜索会话。
///
/// 不变式：`S(low) ≥ T`、`S(high) < T`（`S` 为同规格 VMAF，`T` 为用户目标）。
/// 双口径时，全规格只在搜索结束后单独测一次用于告警，不参与达标判定——降规格时
/// 「放大回源分辨率再比」的分数反映的是降规格损失，不是编码质量。
#[derive(Debug, Clone, PartialEq)]
pub struct CrfSearcher {
    target_score: VmafScore,
    low: ConstantRateFactor,
    high: ConstantRateFactor,
    /// 是否双口径（发生降规格或降帧）：决定搜索后是否测全规格并标注轮次口径。
    dual_spec: bool,
    /// 已测过的 (CRF, 同规格分)，按时间顺序；尾部两点用来估斜率。
    measurements: Vec<(ConstantRateFactor, f64)>,
}

impl CrfSearcher {
    /// 按目标分数、输出显示像素数与是否双口径创建搜索会话。
    ///
    /// 初始区间由 [`suggest_crf_range_by_pixels`] 给出；`dual_spec` 为真时
    /// 搜索结束后会再测一次全规格分数并在低于目标时发出告警。
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "dual_spec 是会话输入的二元口径标志，调用方按输出规格的 is_reduced() 直接传入"
    )]
    pub fn new(target_score: VmafScore, display_pixels: u32, dual_spec: bool) -> Self {
        Self::with_range(
            target_score,
            suggest_crf_range_by_pixels(display_pixels),
            dual_spec,
        )
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "与公开构造器共享 dual_spec 口径标志，仅内部转调用"
    )]
    fn with_range(target_score: VmafScore, range: CrfRange, dual_spec: bool) -> Self {
        Self {
            target_score,
            low: range.low(),
            high: range.high(),
            dual_spec,
            measurements: Vec::new(),
        }
    }

    /// 当前搜索区间。
    pub fn bounds(&self) -> CrfRange {
        CrfRange::new(self.low, self.high)
    }

    /// 构造一轮测量的日志记录（区间取当前值）。
    fn round_record(
        &self,
        round: u8,
        crf: ConstantRateFactor,
        score: f64,
        kind: RoundKind,
    ) -> RoundRecord {
        RoundRecord {
            round,
            crf,
            score,
            range: self.bounds(),
            kind,
            dual_spec: self.dual_spec,
        }
    }

    /// 某 CRF 已记录的同规格分数；未测过时为 `None`。
    fn same_spec_score(&self, crf: ConstantRateFactor) -> Option<f64> {
        self.measurements
            .iter()
            .find(|(known, _)| *known == crf)
            .map(|(_, score)| *score)
    }

    /// 用已记录的分数与依据封装结论；此时全规格分数尚未测量。
    fn finish(&self, crf: ConstantRateFactor, basis: SearchBasis) -> CrfSearchOutcome {
        CrfSearchOutcome {
            crf,
            target: self.target_score,
            same_spec_score: self.same_spec_score(crf),
            full_spec_score: None,
            basis,
        }
    }

    /// 探测两端点：只测同规格分、判定是否可直接采用边界 CRF。
    ///
    /// 返回 `(结论, 已用轮次)`：结论为 `None` 表示两端都不满足直接采用条件，
    /// 需要继续迭代；轮次经返回值带回，避免 `&mut u8` 出参。
    fn probe_endpoints(
        &mut self,
        measurer: &mut impl SampleMeasurer,
        journal: &mut impl SearchJournal,
        mut round: u8,
    ) -> Result<(Option<CrfSearchOutcome>, u8)> {
        let target = self.target_score.as_f64();

        let Some(low_score) = measurer.measure(self.low)? else {
            journal.warning("下界 VMAF 无法测得，退回最优画质 CRF");
            return Ok((
                Some(self.finish(
                    self.low,
                    SearchBasis::LowerBoundFloor {
                        cause: FloorCause::LowUnmeasurable,
                    },
                )),
                round,
            ));
        };

        round += 1;
        journal.round(self.round_record(round, self.low, low_score, RoundKind::Endpoint));
        self.record(self.low, low_score);

        if low_score < target {
            journal.note("区间下界已无法达标，采用最优画质 CRF");
            return Ok((
                Some(self.finish(
                    self.low,
                    SearchBasis::LowerBoundFloor {
                        cause: FloorCause::BelowTarget {
                            score: low_score,
                            target,
                        },
                    },
                )),
                round,
            ));
        }

        let Some(high_score) = measurer.measure(self.high)? else {
            journal.warning("上界 VMAF 无法测得，退回最优画质 CRF");
            // 上界不可测时同样落到下界。
            return Ok((
                Some(self.finish(
                    self.low,
                    SearchBasis::LowerBoundFloor {
                        cause: FloorCause::HighUnmeasurable,
                    },
                )),
                round,
            ));
        };

        round += 1;
        journal.round(self.round_record(round, self.high, high_score, RoundKind::Endpoint));
        self.record(self.high, high_score);

        if high_score >= target {
            journal.note("区间上界已满足目标 VMAF，采用最高压缩率 CRF");
            return Ok((
                Some(self.finish(
                    self.high,
                    SearchBasis::UpperBoundDirect {
                        score: high_score,
                        target,
                    },
                )),
                round,
            ));
        }

        Ok((None, round))
    }

    /// 执行完整搜索会话，返回选定 CRF、依据与（双口径时的）全规格告警事实。
    ///
    /// # Errors
    ///
    /// 测量过程返回 `Err`（如用户取消）时原样上抛。
    pub fn search(
        mut self,
        measurer: &mut impl SampleMeasurer,
        journal: &mut impl SearchJournal,
    ) -> Result<CrfSearchOutcome> {
        let mut outcome = self.search_same_spec(measurer, journal)?;
        if self.dual_spec {
            Self::run_full_spec(measurer, journal, &mut outcome)?;
        }
        Ok(outcome)
    }

    /// 同规格搜索本体：只调用 `measure`，不触碰全规格口径。
    fn search_same_spec(
        &mut self,
        measurer: &mut impl SampleMeasurer,
        journal: &mut impl SearchJournal,
    ) -> Result<CrfSearchOutcome> {
        let target = self.target_score.as_f64();

        let (decision, mut round) = self.probe_endpoints(measurer, journal, 0)?;
        if let Some(outcome) = decision {
            return Ok(outcome);
        }

        let mut hit_crf = None;

        loop {
            let next_crf = self.next_crf(target);

            let Some(score) = measurer.measure(next_crf)? else {
                journal.warning("搜索过程中 VMAF 无法测得，退回当前最优 CRF");
                return Ok(self.finish(self.low, SearchBasis::MeasurementFailedFallback));
            };

            round += 1;
            journal.round(self.round_record(round, next_crf, score, RoundKind::Iterative));

            let target_window = target..=target + TARGET_SCORE_TOLERANCE;
            if target_window.contains(&score) {
                journal.note("命中目标质量区间，搜索结束");
                self.record(next_crf, score);
                hit_crf = Some(next_crf);
                break;
            }

            self.update_bounds(next_crf, score, target);

            if self.high.as_f64() - self.low.as_f64() <= MIN_SEARCH_SPAN {
                journal.note("搜索区间已收缩到 0.5 以内，搜索结束");
                break;
            }

            if round >= MAX_SEARCH_ROUNDS {
                journal.note(&format!("达到最大搜索轮次 {MAX_SEARCH_ROUNDS}，搜索结束"));
                break;
            }
        }

        let crf = hit_crf.unwrap_or(self.low);
        let basis = match self.same_spec_score(crf) {
            Some(score) => SearchBasis::TargetMet { score, target },
            None => SearchBasis::TargetOnly { target },
        };
        Ok(self.finish(crf, basis))
    }

    /// 搜索结束后测一次全规格分数：只用于告警，不改变已选定的 CRF。
    ///
    /// 全规格非取消失败只记警告并继续；取消原样上抛。
    fn run_full_spec(
        measurer: &mut impl SampleMeasurer,
        journal: &mut impl SearchJournal,
        outcome: &mut CrfSearchOutcome,
    ) -> Result<()> {
        let target = outcome.target.as_f64();
        match measurer.measure_full_spec(outcome.crf) {
            Ok(Some(full_score)) => {
                outcome.full_spec_score = Some(full_score);
                if let Some(message) = full_spec_warning(full_score, target, outcome.target_met()) {
                    journal.warning(&message);
                }
            }
            Ok(None) => {}
            Err(error) if Cancelled::is_in(&error) => return Err(error),
            Err(error) => journal.warning(&format!("全规格测量失败：{error:#}")),
        }
        Ok(())
    }

    fn next_crf(&self, target: f64) -> ConstantRateFactor {
        let bisect_mid = f64::midpoint(self.low.as_f64(), self.high.as_f64());

        let Some((interpolated, previous_crf)) = self.interpolation(target) else {
            return ConstantRateFactor::snapped_clamped(bisect_mid);
        };

        let max_step = ((self.high.as_f64() - self.low.as_f64()) * 0.5).clamp(0.5, 8.0);
        let mixed = 0.7 * bisect_mid + 0.3 * interpolated;
        let next = mixed.clamp(self.low.as_f64(), self.high.as_f64()).clamp(
            previous_crf.as_f64() - max_step,
            previous_crf.as_f64() + max_step,
        );
        let snapped = ConstantRateFactor::snapped_clamped(next);

        if snapped == previous_crf || {
            snapped == self.low || snapped == self.high || snapped < self.low || snapped > self.high
        } {
            return self.fallback_candidate(previous_crf);
        }

        snapped
    }

    /// 兜底候选：在区间内挑一个未测过的点，保证搜索有进展。
    ///
    /// 二分中点可能恰好是上一次测过的 CRF，此时区间不会收缩，
    /// 循环会原地打转到轮次上限，每一轮都是一次真实的编码 + 测量。
    fn fallback_candidate(&self, previous_crf: ConstantRateFactor) -> ConstantRateFactor {
        let mid = ConstantRateFactor::snapped_clamped(f64::midpoint(
            self.low.as_f64(),
            self.high.as_f64(),
        ));
        let low = self.low;
        let high = self.high;

        for candidate in [mid, low, high] {
            if candidate != previous_crf && candidate >= low && candidate <= high {
                return candidate;
            }
        }

        // 区间已窄到没有其它网格点：交由收敛判据退出。
        mid
    }

    fn interpolation(&self, target: f64) -> Option<(f64, ConstantRateFactor)> {
        let (previous_crf, previous_score) = *self.measurements.last()?;
        let (earlier_crf, earlier_score) = *self
            .measurements
            .get(self.measurements.len().checked_sub(2)?)?;

        let slope = trusted_slope(
            previous_crf.as_f64() - earlier_crf.as_f64(),
            previous_score - earlier_score,
        )?;

        let gap = target - previous_score;
        Some((previous_crf.as_f64() + gap / slope, previous_crf))
    }

    fn update_bounds(&mut self, crf: ConstantRateFactor, score: f64, target: f64) {
        if score >= target {
            self.low = crf;
        } else {
            self.high = crf;
        }

        self.record(crf, score);
    }

    fn record(&mut self, crf: ConstantRateFactor, score: f64) {
        if let Some(slot) = self
            .measurements
            .iter_mut()
            .find(|(known, _)| *known == crf)
        {
            // 同一 CRF 再次被测量：保留最新分数，旧的可能是过时的。
            slot.1 = score;
            return;
        }

        self.measurements.push((crf, score));
    }
}

/// 全规格低于目标时的告警文案；达标时返回 `None`。
///
/// 文案必须说明同规格是否达标：下界保底时同规格本身可能就没达标，
/// 不能一律写「同规格已达标」。
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "告警只需二分的达标事实，与 CrfSearchOutcome::target_met 直接对应"
)]
fn full_spec_warning(full_score: f64, target: f64, same_spec_met: bool) -> Option<String> {
    if full_score >= target {
        return None;
    }

    let same_spec_note = if same_spec_met {
        "同规格已达标"
    } else {
        "同规格亦未达标"
    };
    Some(format!(
        "全规格 VMAF {full_score:.2} < 目标 {target}，来自降规格损失（{same_spec_note}），不代表编码异常"
    ))
}

fn trusted_slope(crf_delta: f64, vmaf_delta: f64) -> Option<f64> {
    if crf_delta.abs() < 0.01 || vmaf_delta.abs() < 0.01 {
        return None;
    }

    let slope = vmaf_delta / crf_delta;
    (slope.is_finite() && (-10.0..-0.1).contains(&slope)).then_some(slope)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 初始区间按输出**显示**像素分档：每档起点、阈值下方一像素与 8K 都要落在正确的带里。
    #[test]
    fn range_tiers_follow_display_pixels() {
        let cases = [
            (Resolution::Uhd.pixels(), 24.0, 55.0),
            (Resolution::Uhd.pixels() - 1, 22.0, 52.0),
            (Resolution::Qhd.pixels(), 22.0, 52.0),
            (Resolution::Qhd.pixels() - 1, 20.0, 50.0),
            (Resolution::Fhd.pixels(), 20.0, 50.0),
            (Resolution::Fhd.pixels() - 1, 18.0, 45.0),
            (Resolution::Hd.pixels(), 18.0, 45.0),
            (Resolution::Hd.pixels() - 1, 16.0, 40.0),
            (0, 16.0, 40.0),
            // 8K 及更高仍按 4K 档，不继续放宽上界。
            (Resolution::Uhd.pixels() * 4, 24.0, 55.0),
        ];

        for (pixels, low, high) in cases {
            let range = suggest_crf_range_by_pixels(pixels);
            assert_eq!(range.low().as_f64(), low, "pixels={pixels} 的下界");
            assert_eq!(range.high().as_f64(), high, "pixels={pixels} 的上界");
            assert!(
                range.low() < range.high(),
                "pixels={pixels} 的区间应有序：{range:?}"
            );
        }
    }

    #[test]
    fn search_basis_renders_the_existing_wording() {
        assert_eq!(
            SearchBasis::LowerBoundFloor {
                cause: FloorCause::LowUnmeasurable
            }
            .to_string(),
            "下界保底：下界 VMAF 无法测得"
        );
        assert_eq!(
            SearchBasis::LowerBoundFloor {
                cause: FloorCause::HighUnmeasurable
            }
            .to_string(),
            "下界保底：上界 VMAF 无法测得"
        );
        assert_eq!(
            SearchBasis::LowerBoundFloor {
                cause: FloorCause::BelowTarget {
                    score: 80.0,
                    target: 88.0
                }
            }
            .to_string(),
            "下界保底：同规格 80.00 < 目标 88"
        );
        assert_eq!(
            SearchBasis::UpperBoundDirect {
                score: 92.5,
                target: 88.0
            }
            .to_string(),
            "上界直采：同规格 92.50 ≥ 目标 88"
        );
        assert_eq!(
            SearchBasis::MeasurementFailedFallback.to_string(),
            "搜索中测量失败，退回下界"
        );
        assert_eq!(
            SearchBasis::TargetMet {
                score: 88.75,
                target: 88.0
            }
            .to_string(),
            "同规格 88.75 ≥ 目标 88"
        );
        assert_eq!(
            SearchBasis::TargetOnly { target: 88.0 }.to_string(),
            "目标 VMAF 88"
        );
    }

    #[test]
    fn full_spec_warning_explains_the_downscale_loss() {
        let warning = full_spec_warning(80.0, 88.0, true).expect("低于目标应有告警");
        assert!(warning.contains("来自降规格损失"), "{warning}");
        assert!(warning.contains("同规格已达标"), "{warning}");
        assert!(warning.contains("80.00"), "应带全规格分数：{warning}");

        // 同规格本身没达标时，文案不能反着写。
        let warning = full_spec_warning(80.0, 88.0, false).expect("低于目标应有告警");
        assert!(warning.contains("同规格亦未达标"), "{warning}");
    }

    #[test]
    fn full_spec_at_or_above_target_does_not_warn() {
        assert_eq!(full_spec_warning(88.0, 88.0, true), None);
        assert_eq!(full_spec_warning(92.0, 88.0, true), None);
    }
}
