//! CRF 搜索会话的行为契约：给定一条同规格测量曲线，返回的 CRF 应让**同规格** VMAF 落在目标附近。
//!
//! 全规格不参与达标判定，只在双口径搜索结束后测一次用于告警。
//! 刻意不约束轮次、候选顺序——那些是实现细节，调整算法不应该改测试。

use anyhow::Result;
use media_box_core::crf_search::{
    CrfSearcher, FloorCause, RoundRecord, SampleMeasurer, SearchBasis, SearchJournal,
};
use media_box_core::interrupter::Cancelled;
use media_box_core::resolution::Resolution;
use media_box_core::value::{ConstantRateFactor, VmafScore};

/// 合成曲线：`S(c) = 100 - slope·(c-10)`，`F(c) = S(c) - gap(c)`。
/// `gap` 只用于验证「全规格差值不影响选点」，不参与搜索。
struct Curve {
    slope: f64,
    gap: fn(f64) -> f64,
    /// 第 N 次同规格测量开始返回失败（模拟样本反复编码失败）。
    fail_from: Option<usize>,
    calls: Vec<ConstantRateFactor>,
    full_calls: Vec<ConstantRateFactor>,
}

impl Curve {
    fn new(slope: f64, gap: fn(f64) -> f64) -> Self {
        Self {
            slope,
            gap,
            fail_from: None,
            calls: Vec::new(),
            full_calls: Vec::new(),
        }
    }

    fn same_spec(&self, crf: ConstantRateFactor) -> f64 {
        100.0 - self.slope * (crf.as_f64() - 10.0)
    }

    fn full_spec(&self, crf: ConstantRateFactor) -> f64 {
        self.same_spec(crf) - (self.gap)(crf.as_f64())
    }
}

impl SampleMeasurer for Curve {
    fn measure(&mut self, crf: ConstantRateFactor) -> Result<Option<f64>> {
        self.calls.push(crf);

        if self
            .fail_from
            .is_some_and(|limit| self.calls.len() >= limit)
        {
            return Ok(None);
        }

        Ok(Some(self.same_spec(crf)))
    }

    fn measure_full_spec(&mut self, crf: ConstantRateFactor) -> Result<Option<f64>> {
        self.full_calls.push(crf);
        Ok(Some(self.full_spec(crf)))
    }
}

struct CancellingCurve;

impl SampleMeasurer for CancellingCurve {
    fn measure(&mut self, _crf: ConstantRateFactor) -> Result<Option<f64>> {
        Err(anyhow::Error::new(Cancelled))
    }

    fn measure_full_spec(&mut self, _crf: ConstantRateFactor) -> Result<Option<f64>> {
        Err(anyhow::Error::new(Cancelled))
    }
}

/// 同规格正常、全规格测量失败（非取消）。
struct FullFailsCurve(Curve);

impl SampleMeasurer for FullFailsCurve {
    fn measure(&mut self, crf: ConstantRateFactor) -> Result<Option<f64>> {
        self.0.measure(crf)
    }

    fn measure_full_spec(&mut self, _crf: ConstantRateFactor) -> Result<Option<f64>> {
        anyhow::bail!("全规格测量炸了")
    }
}

/// 同规格正常、全规格测量被取消。
struct FullCancelsCurve(Curve);

impl SampleMeasurer for FullCancelsCurve {
    fn measure(&mut self, crf: ConstantRateFactor) -> Result<Option<f64>> {
        self.0.measure(crf)
    }

    fn measure_full_spec(&mut self, _crf: ConstantRateFactor) -> Result<Option<f64>> {
        Err(anyhow::Error::new(Cancelled))
    }
}

/// 同规格正常、全规格返回「无分数」。
struct FullNoneCurve(Curve);

impl SampleMeasurer for FullNoneCurve {
    fn measure(&mut self, crf: ConstantRateFactor) -> Result<Option<f64>> {
        self.0.measure(crf)
    }

    fn measure_full_spec(&mut self, _crf: ConstantRateFactor) -> Result<Option<f64>> {
        Ok(None)
    }
}

#[derive(Default)]
struct RecordingJournal {
    rounds: Vec<RoundRecord>,
    notes: Vec<String>,
    warnings: Vec<String>,
}

impl SearchJournal for RecordingJournal {
    fn round(&mut self, record: RoundRecord) {
        self.rounds.push(record);
    }

    fn note(&mut self, message: &str) {
        self.notes.push(message.to_owned());
    }

    fn warning(&mut self, message: &str) {
        self.warnings.push(message.to_owned());
    }
}

fn searcher(target: f64) -> CrfSearcher {
    CrfSearcher::new(
        VmafScore::new(target).expect("目标必须在 1..=100"),
        Resolution::Fhd.pixels(),
        true,
    )
}

/// 用户视角的达标判据：不能欠（< T - 0.5），也不能白送体积（> T + 2）。
fn assert_meets_target(curve: &Curve, crf: ConstantRateFactor, target: f64) {
    let score = curve.same_spec(crf);

    assert!(
        score >= target - 0.5,
        "质量不达标：target={target} crf={crf:?} vmaf={score:.2}"
    );
    assert!(
        score <= target + 2.0,
        "过度牺牲体积：target={target} crf={crf:?} vmaf={score:.2}"
    );
}

#[test]
fn lands_on_target_for_reachable_targets() {
    for target in [70.0, 80.0, 88.0, 91.0] {
        let searcher = searcher(target);
        let mut curve = Curve::new(0.8, |_| 1.0);
        let mut journal = RecordingJournal::default();

        let result = searcher
            .search(&mut curve, &mut journal)
            .expect("搜索不应失败");

        assert_meets_target(&curve, result.crf, target);
        assert!(result.target_met(), "命中目标应标记达标：{result:?}");
        assert_eq!(
            result.same_spec_score,
            Some(curve.same_spec(result.crf)),
            "结论应携带选定 CRF 的同规格分数"
        );
    }
}

#[test]
fn spec_gap_does_not_change_the_selected_crf() {
    // 同斜率、不同全规格差值（含随 CRF 变化的非线性 gap）必须选出同一个 CRF：
    // 全规格只做告警，不能影响达标判定。
    let targets = [80.0, 88.0];
    for target in targets {
        let mut small_gap = Curve::new(0.8, |_| 1.0);
        let small_crf = searcher(target)
            .search(&mut small_gap, &mut RecordingJournal::default())
            .expect("搜索不应失败")
            .crf;

        let mut large_gap =
            Curve::new(0.8, |crf| 0.5 + 2.5 * ((crf - 20.0).max(0.0) / 10.0).sqrt());
        let large_crf = searcher(target)
            .search(&mut large_gap, &mut RecordingJournal::default())
            .expect("搜索不应失败")
            .crf;

        assert_eq!(
            small_crf, large_crf,
            "target={target} 时全规格差值改变了选点：{small_crf:?} vs {large_crf:?}"
        );
    }
}

/// 依据必须与实测的达标侧一致：偏高时不能说「< 目标」。
#[test]
fn basis_reports_the_correct_side_of_the_target() {
    let target = 80.0;
    let mut curve = Curve::new(0.8, |_| 1.0);
    let result = searcher(target)
        .search(&mut curve, &mut RecordingJournal::default())
        .expect("搜索不应失败");
    let score = curve.same_spec(result.crf);
    let basis = result.basis.to_string();

    assert!(score > target + 0.5, "用例应明确落在容差带上方：{score:.2}");
    assert!(matches!(result.basis, SearchBasis::TargetMet { .. }));
    assert!(
        !basis.contains("< 目标"),
        "高于目标时依据不应写「< 目标」：{basis}"
    );
    assert!(basis.contains("≥ 目标 80"), "依据应如实说明偏高：{basis}");
}

#[test]
fn returns_best_quality_when_the_target_is_out_of_reach() {
    // 连下界（20）都只有 92 分，目标 99 不可达。
    let searcher = searcher(99.0);
    let range = searcher.bounds();
    let mut curve = Curve::new(0.8, |_| 1.0);

    let result = searcher
        .search(&mut curve, &mut RecordingJournal::default())
        .expect("不可达也应正常返回");

    assert_eq!(result.crf, range.low(), "应退到最优画质");
    assert!(curve.same_spec(result.crf) < 99.0);
    assert!(
        matches!(
            result.basis,
            SearchBasis::LowerBoundFloor {
                cause: FloorCause::BelowTarget { .. }
            }
        ),
        "不可达目标应给出下界保底依据：{:?}",
        result.basis
    );
    assert!(result.basis.to_string().contains("下界保底"));
    assert!(!result.target_met(), "下界保底时同规格未达标");
}

#[test]
fn returns_max_compression_when_the_target_is_already_met() {
    // 上界（50）就有 68 分，目标 60 只要求更低的画质。
    let searcher = searcher(60.0);
    let range = searcher.bounds();
    let mut curve = Curve::new(0.8, |_| 1.0);

    let result = searcher
        .search(&mut curve, &mut RecordingJournal::default())
        .expect("搜索不应失败");

    assert_eq!(result.crf, range.high(), "应退到最高压缩率");
    assert!(
        matches!(result.basis, SearchBasis::UpperBoundDirect { .. }),
        "应标记上界直采：{:?}",
        result.basis
    );
    let basis = result.basis.to_string();
    assert!(
        basis.contains("上界直采") && basis.contains("≥ 目标 60"),
        "{basis}"
    );
    assert!(result.target_met());
}

#[test]
fn stays_inside_the_suggested_range_and_grid() {
    let searcher = searcher(88.0);
    let range = searcher.bounds();
    let mut curve = Curve::new(0.8, |_| 1.0);

    searcher
        .search(&mut curve, &mut RecordingJournal::default())
        .expect("搜索不应失败");

    for crf in &curve.calls {
        assert!(
            (range.low()..=range.high()).contains(crf),
            "测量越界：{crf:?} 不在 [{:?}, {:?}]",
            range.low(),
            range.high()
        );
        assert!(
            (crf.as_f64() * 4.0).fract().abs() < 1e-9,
            "不在 0.25 网格：{crf:?}"
        );
    }
}

#[test]
fn keeps_the_measurement_budget_bounded() {
    let searcher = searcher(88.0);
    let mut curve = Curve::new(0.8, |_| 1.0);

    searcher
        .search(&mut curve, &mut RecordingJournal::default())
        .expect("搜索不应失败");

    // 每次测量 = 一次样本编码 + 一次 VMAF，成本是用户能感知的；只给宽松上界，不锁轨迹。
    assert!(
        curve.calls.len() <= 16,
        "测量 {} 次，超出预算",
        curve.calls.len()
    );
}

/// 测量失败可以发生在端点或迭代循环；两处都要能保底返回。
#[test]
fn survives_measurement_failures() {
    for fail_from in [3, 5, 8, 11] {
        let searcher = searcher(88.0);
        let range = searcher.bounds();
        let mut curve = Curve::new(0.8, |_| 1.0);
        curve.fail_from = Some(fail_from);

        let result = searcher
            .search(&mut curve, &mut RecordingJournal::default())
            .expect("测量失败不应变成硬错误");

        assert!(
            (range.low()..=range.high()).contains(&result.crf),
            "fail_from={fail_from} 时 CRF 越界：{:?}",
            result.crf
        );
        assert!(
            !result.basis.to_string().is_empty(),
            "fail_from={fail_from} 时应给出保底依据"
        );
    }
}

#[test]
fn propagates_cancellation() {
    let searcher = searcher(88.0);

    let error = searcher
        .search(&mut CancellingCurve, &mut RecordingJournal::default())
        .expect_err("取消必须向上传播");

    assert!(Cancelled::is_in(&error));
}

/// 单口径时搜索会话不请求全规格测量，轮次记录也标为单口径。
#[test]
fn single_spec_search_never_measures_full_spec() {
    let searcher = CrfSearcher::new(
        VmafScore::new(88.0).expect("目标必须在 1..=100"),
        Resolution::Fhd.pixels(),
        false,
    );
    let mut curve = Curve::new(0.8, |_| 1.0);
    let mut journal = RecordingJournal::default();

    let result = searcher
        .search(&mut curve, &mut journal)
        .expect("搜索不应失败");

    // 命中窗口 [88, 89]：S(24) = 88.8。
    let score = 100.0 - 0.8 * (result.crf.as_f64() - 10.0);
    assert!(
        (88.0..=89.0).contains(&score),
        "crf={:?} vmaf={score}",
        result.crf
    );
    assert!(curve.full_calls.is_empty(), "单口径不该测全规格");
    assert_eq!(result.full_spec_score, None);
    assert!(journal.rounds.iter().all(|record| !record.dual_spec));
    assert!(!result.basis.to_string().contains("全规格"));
}

/// 双口径时全规格只在搜索结束后测一次，且针对选定 CRF。
#[test]
fn dual_spec_measures_full_spec_once_after_selection() {
    let searcher = searcher(88.0);
    let mut curve = Curve::new(0.8, |_| 1.0);
    let mut journal = RecordingJournal::default();

    let result = searcher
        .search(&mut curve, &mut journal)
        .expect("搜索不应失败");

    assert_eq!(
        curve.full_calls,
        vec![result.crf],
        "全规格应对选定 CRF 测一次"
    );
    assert_eq!(
        result.full_spec_score,
        Some(curve.full_spec(result.crf)),
        "结论应携带全规格分数"
    );
    assert!(journal.rounds.iter().all(|record| record.dual_spec));
    assert!(journal.rounds.len() >= 2, "端点探测也应留下轮次记录");
}

/// 同一次搜索不重复测量同一个 CRF：每次测量 = 一次样本编码 + 一次 VMAF。
#[test]
fn never_measures_the_same_crf_twice() {
    use std::collections::HashSet;

    for slope in [0.3, 0.8, 2.0] {
        for target in [60.0, 80.0, 90.0] {
            let searcher = searcher(target);
            let mut curve = Curve::new(slope, |_| 1.0);
            searcher
                .search(&mut curve, &mut RecordingJournal::default())
                .expect("搜索不应失败");

            let mut seen = HashSet::new();
            for crf in &curve.calls {
                assert!(
                    seen.insert(*crf),
                    "slope={slope} target={target} 重复测量了 {crf:?}"
                );
            }
            assert!(
                curve.calls.len() <= 16,
                "slope={slope} target={target} 测量 {} 次，超出预算",
                curve.calls.len()
            );
        }
    }
}

/// 全规格低于目标时由会话发出告警，并说明同规格是否达标。
#[test]
fn full_spec_below_target_warns_with_same_spec_status() {
    let searcher = searcher(88.0);
    let mut curve = Curve::new(0.8, |_| 5.0);
    let mut journal = RecordingJournal::default();

    let result = searcher
        .search(&mut curve, &mut journal)
        .expect("搜索不应失败");

    assert!(result.target_met());
    assert_eq!(journal.warnings.len(), 1, "{:?}", journal.warnings);
    let warning = &journal.warnings[0];
    assert!(warning.contains("来自降规格损失"), "{warning}");
    assert!(warning.contains("同规格已达标"), "{warning}");
    assert!(warning.contains("全规格 VMAF"), "{warning}");
}

#[test]
fn full_spec_warning_reports_when_same_spec_also_missed() {
    // 目标 99 不可达：下界保底且同规格未达标。
    let searcher = searcher(99.0);
    let mut curve = Curve::new(0.8, |_| 5.0);
    let mut journal = RecordingJournal::default();

    let result = searcher
        .search(&mut curve, &mut journal)
        .expect("搜索不应失败");

    assert!(!result.target_met());
    assert_eq!(journal.warnings.len(), 1, "{:?}", journal.warnings);
    assert!(
        journal.warnings[0].contains("同规格亦未达标"),
        "{:?}",
        journal.warnings
    );
}

#[test]
fn full_spec_at_or_above_target_does_not_warn() {
    // 目标 60 上界直采：S(50)=68，gap 为 0 时全规格 68 ≥ 60，不告警。
    let searcher = searcher(60.0);
    let mut curve = Curve::new(0.8, |_| 0.0);
    let mut journal = RecordingJournal::default();

    let result = searcher
        .search(&mut curve, &mut journal)
        .expect("搜索不应失败");

    assert!(result.full_spec_score.is_some_and(|score| score >= 60.0));
    assert!(journal.warnings.is_empty(), "{:?}", journal.warnings);
}

#[test]
fn full_spec_failure_warns_and_keeps_outcome() {
    let searcher = searcher(88.0);
    let mut curve = FullFailsCurve(Curve::new(0.8, |_| 1.0));
    let mut journal = RecordingJournal::default();

    let result = searcher
        .search(&mut curve, &mut journal)
        .expect("全规格失败不应拖垮搜索");

    assert_eq!(result.full_spec_score, None);
    assert!(
        journal
            .warnings
            .iter()
            .any(|warning| warning.contains("全规格测量失败") && warning.contains("全规格测量炸了")),
        "{:?}",
        journal.warnings
    );
}

#[test]
fn full_spec_none_does_not_warn() {
    let searcher = searcher(88.0);
    let mut curve = FullNoneCurve(Curve::new(0.8, |_| 1.0));
    let mut journal = RecordingJournal::default();

    let result = searcher
        .search(&mut curve, &mut journal)
        .expect("搜索不应失败");

    assert_eq!(result.full_spec_score, None);
    assert!(journal.warnings.is_empty(), "{:?}", journal.warnings);
}

#[test]
fn full_spec_cancellation_propagates() {
    let searcher = searcher(88.0);
    let mut curve = FullCancelsCurve(Curve::new(0.8, |_| 1.0));

    let error = searcher
        .search(&mut curve, &mut RecordingJournal::default())
        .expect_err("全规格取消必须向上传播");

    assert!(Cancelled::is_in(&error));
}
