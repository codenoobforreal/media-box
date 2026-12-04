//! CRF 搜索的行为契约：给定一条测量曲线，返回的 CRF 应让**全规格** VMAF 落在目标附近。
//!
//! 刻意不约束轮次、候选顺序、标定公式——那些是实现细节，调整算法不应该改测试。

use anyhow::Result;
use media_box_core::crf_search::{CrfSearcher, RoundRecord, SampleMeasurer, SearchJournal};
use media_box_core::interrupter::Cancelled;
use media_box_core::resolution::Resolution;
use media_box_core::value::{ConstantRateFactor, VmafScore};
use media_box_core::vmaf::VmafMeasureMode;

/// 合成曲线：`S(c) = 100 - slope·(c-10)`，`F(c) = S(c) - gap(c)`。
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
    let score = curve.full_spec(crf);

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
fn lands_on_target_when_the_spec_gap_curves_with_crf() {
    // 同规格与全规格的差值随 CRF 非线性变化：标定必有残差，收尾修正要能把它收回来。
    fn gap(crf: f64) -> f64 {
        0.5 + 2.5 * ((crf - 20.0).max(0.0) / 10.0).sqrt()
    }

    let searcher = searcher(88.0);
    let mut curve = Curve::new(0.8, gap);

    let result = searcher
        .search(&mut curve, &mut SilentJournal)
        .expect("搜索不应失败");

    // 同时约束下界与体积：只验下界时，任何过度保守的 CRF 都能通过。
    assert_meets_target(&curve, result.crf, 88.0);
}

/// 收尾依据必须与实测的达标侧一致：偏高时不能说「< 目标」。
#[test]
fn basis_reports_the_correct_side_of_the_target() {
    // 该曲线收敛点全规格约 80.80（高于目标 80 超过收尾容差 0.5）。
    // 旧实现在「偏高」分支落进兜底文案，输出「全规格 80.80 < 目标 80，无法修正」。
    let target = 80.0;
    let mut curve = Curve::new(0.8, |_| 1.0);
    let result = searcher(target)
        .search(&mut curve, &mut SilentJournal)
        .expect("搜索不应失败");
    let score = curve.full_spec(result.crf);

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
    assert!(curve.full_spec(result.crf) < 99.0);
    // 保底路径的依据应说明原因。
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
    // 上界直采的依据应引用实测分数与目标。
    assert!(
        result.basis.contains("上界直采") && result.basis.contains("≥ 目标 60"),
        "依据应说明直采原因：{}",
        result.basis
    );
}

#[test]
fn upper_bound_must_meet_full_spec_not_just_same_spec() {
    // 上界（50）同规格 68 ≥ 目标 65，但全规格只有 63：
    // 双口径下不能因为同规格达标就直接返回最高压缩率 CRF。
    // 修复前此用例返回 50（全规格 63 < 64.5），修复后应搜索到全规格达标的点。
    let searcher = searcher(65.0);
    let mut curve = Curve::new(0.8, |_| 5.0);

    let result = searcher
        .search(&mut curve, &mut SilentJournal)
        .expect("搜索不应失败");

    assert_meets_target(&curve, result.crf, 65.0);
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

/// 测量失败可以发生在端点、迭代循环或收尾全规格核对；三处都要能保底返回。
#[test]
fn survives_measurement_failures() {
    // 3 = 上界同规格（端点保底）；5 = 迭代候选；8/11 = 收尾或标定补测。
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

/// 无降规格：全规格与同规格是同一次测量，搜索不应请求全规格口径。
struct SingleSpecCurve {
    slope: f64,
    calls: Vec<ConstantRateFactor>,
}

impl SampleMeasurer for SingleSpecCurve {
    #[expect(
        clippy::panic_in_result_fn,
        reason = "测试替身用断言锁定测量口径，断言失败即测试失败"
    )]
    fn measure(&mut self, crf: ConstantRateFactor, mode: VmafMeasureMode) -> Result<Option<f64>> {
        assert_eq!(
            mode,
            VmafMeasureMode::SameSpec,
            "单口径模式不应请求全规格测量"
        );
        self.calls.push(crf);

        Ok(Some(100.0 - self.slope * (crf.as_f64() - 10.0)))
    }

    fn full_spec_is_distinct(&self) -> bool {
        false
    }
}

#[test]
fn skips_dual_spec_work_when_nothing_is_reduced() {
    let searcher = searcher(88.0);
    let mut curve = SingleSpecCurve {
        slope: 0.8,
        calls: Vec::new(),
    };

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
    // 单口径下依据应说明「未降规格」。
    assert!(
        result.basis.contains("未降规格"),
        "单口径依据应说明口径：{}",
        result.basis
    );

    // 双口径下同样的曲线要测 10 次（含 4 次冗余的全规格），单口径只测 6 次。
    assert!(
        curve.calls.len() <= 7,
        "测量 {} 次，未跳过冗余的全规格测量",
        curve.calls.len()
    );
}
