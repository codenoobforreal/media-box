//! CRF 搜索的行为契约：给定一条同规格测量曲线，返回的 CRF 应让**同规格** VMAF 落在目标附近。
//!
//! 全规格不参与达标判定，只在搜索完成后由调用方单独测一次做告警。
//! 刻意不约束轮次、候选顺序——那些是实现细节，调整算法不应该改测试。

use anyhow::Result;
use media_box_core::crf_search::{CrfSearcher, RoundRecord, SampleMeasurer, SearchJournal};
use media_box_core::interrupter::Cancelled;
use media_box_core::resolution::Resolution;
use media_box_core::value::{ConstantRateFactor, VmafScore};
use media_box_core::vmaf::VmafMeasureMode;

/// 合成曲线：`S(c) = 100 - slope·(c-10)`，`F(c) = S(c) - gap(c)`。
/// `gap` 只用于验证「全规格差值不影响选点」，不参与搜索。
struct Curve {
    slope: f64,
    gap: fn(f64) -> f64,
    /// 第 N 次测量开始返回失败（模拟样本反复编码失败）。
    fail_from: Option<usize>,
    calls: Vec<ConstantRateFactor>,
}

impl Curve {
    fn new(slope: f64, gap: fn(f64) -> f64) -> Self {
        Self {
            slope,
            gap,
            fail_from: None,
            calls: Vec::new(),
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
    fn measure(&mut self, crf: ConstantRateFactor, mode: VmafMeasureMode) -> Result<Option<f64>> {
        self.calls.push(crf);

        if self
            .fail_from
            .is_some_and(|limit| self.calls.len() >= limit)
        {
            return Ok(None);
        }

        Ok(Some(match mode {
            VmafMeasureMode::SameSpec => self.same_spec(crf),
            VmafMeasureMode::FullSpec => self.full_spec(crf),
        }))
    }
}

struct CancellingCurve;

impl SampleMeasurer for CancellingCurve {
    fn measure(&mut self, _crf: ConstantRateFactor, _mode: VmafMeasureMode) -> Result<Option<f64>> {
        Err(anyhow::Error::new(Cancelled))
    }
}

#[derive(Default)]
struct SilentJournal;

impl SearchJournal for SilentJournal {
    fn round(&mut self, _record: RoundRecord) {}
    fn note(&mut self, _message: &str) {}
    fn warning(&mut self, _message: &str) {}
}

fn searcher(target: f64) -> CrfSearcher {
    CrfSearcher::new(
        VmafScore::new(target).expect("目标必须在 1..=100"),
        Resolution::Fhd,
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

        let result = searcher
            .search(&mut curve, &mut SilentJournal)
            .expect("搜索不应失败");

        assert_meets_target(&curve, result.crf, target);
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
            .search(&mut small_gap, &mut SilentJournal)
            .expect("搜索不应失败")
            .crf;

        let mut large_gap =
            Curve::new(0.8, |crf| 0.5 + 2.5 * ((crf - 20.0).max(0.0) / 10.0).sqrt());
        let large_crf = searcher(target)
            .search(&mut large_gap, &mut SilentJournal)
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
        .search(&mut curve, &mut SilentJournal)
        .expect("搜索不应失败");
    let score = curve.same_spec(result.crf);

    assert!(score > target + 0.5, "用例应明确落在容差带上方：{score:.2}");
    assert!(
        !result.basis.contains("< 目标"),
        "高于目标时依据不应写「< 目标」：{}",
        result.basis
    );
    assert!(
        result.basis.contains("≥ 目标 80"),
        "依据应如实说明偏高：{}",
        result.basis
    );
}

#[test]
fn returns_best_quality_when_the_target_is_out_of_reach() {
    // 连下界（20）都只有 92 分，目标 99 不可达。
    let searcher = searcher(99.0);
    let range = searcher.bounds();
    let mut curve = Curve::new(0.8, |_| 1.0);

    let result = searcher
        .search(&mut curve, &mut SilentJournal)
        .expect("不可达也应正常返回");

    assert_eq!(result.crf, range.low(), "应退到最优画质");
    assert!(curve.same_spec(result.crf) < 99.0);
    assert!(
        result.basis.contains("下界保底"),
        "不可达目标的依据应说明保底：{}",
        result.basis
    );
}

#[test]
fn returns_max_compression_when_the_target_is_already_met() {
    // 上界（50）就有 68 分，目标 60 只要求更低的画质。
    let searcher = searcher(60.0);
    let range = searcher.bounds();
    let mut curve = Curve::new(0.8, |_| 1.0);

    let result = searcher
        .search(&mut curve, &mut SilentJournal)
        .expect("搜索不应失败");

    assert_eq!(result.crf, range.high(), "应退到最高压缩率");
    assert!(
        result.basis.contains("上界直采") && result.basis.contains("≥ 目标 60"),
        "依据应说明直采原因：{}",
        result.basis
    );
}

#[test]
fn stays_inside_the_suggested_range_and_grid() {
    let searcher = searcher(88.0);
    let range = searcher.bounds();
    let mut curve = Curve::new(0.8, |_| 1.0);

    searcher
        .search(&mut curve, &mut SilentJournal)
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
        .search(&mut curve, &mut SilentJournal)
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
            .search(&mut curve, &mut SilentJournal)
            .expect("测量失败不应变成硬错误");

        assert!(
            (range.low()..=range.high()).contains(&result.crf),
            "fail_from={fail_from} 时 CRF 越界：{:?}",
            result.crf
        );
        assert!(
            !result.basis.is_empty(),
            "fail_from={fail_from} 时应给出保底依据"
        );
    }
}

#[test]
fn propagates_cancellation() {
    let searcher = searcher(88.0);

    let error = searcher
        .search(&mut CancellingCurve, &mut SilentJournal)
        .expect_err("取消必须向上传播");

    assert!(Cancelled::is_in(&error));
}

/// 搜索阶段不应请求全规格口径：它只在完成后由调用方单独测一次。
struct SameSpecOnlyCurve {
    calls: Vec<ConstantRateFactor>,
}

impl SampleMeasurer for SameSpecOnlyCurve {
    #[expect(
        clippy::panic_in_result_fn,
        reason = "测试替身用断言锁定测量口径，断言失败即测试失败"
    )]
    fn measure(&mut self, crf: ConstantRateFactor, mode: VmafMeasureMode) -> Result<Option<f64>> {
        assert_eq!(mode, VmafMeasureMode::SameSpec, "搜索不应请求全规格测量");
        self.calls.push(crf);

        Ok(Some(100.0 - 0.8 * (crf.as_f64() - 10.0)))
    }
}

#[test]
fn search_never_measures_full_spec() {
    let searcher = searcher(88.0);
    let mut curve = SameSpecOnlyCurve { calls: Vec::new() };

    let result = searcher
        .search(&mut curve, &mut SilentJournal)
        .expect("搜索不应失败");

    // 命中窗口 [88, 89]：S(24) = 88.8。
    let score = 100.0 - 0.8 * (result.crf.as_f64() - 10.0);
    assert!(
        (88.0..=89.0).contains(&score),
        "crf={:?} vmaf={score}",
        result.crf
    );
    assert!(
        !result.basis.contains("全规格"),
        "搜索依据不应引用全规格分数：{}",
        result.basis
    );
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
                .search(&mut curve, &mut SilentJournal)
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
