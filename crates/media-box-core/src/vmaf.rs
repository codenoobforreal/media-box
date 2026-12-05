//! libvmaf 滤镜图构造：同规格 / 全规格两种测量口径。

use crate::resolution::Resolution;
use std::sync::LazyLock;

/// 构造 VMAF 滤镜图所需的最小视频规格。
///
/// 刻意不依赖 `encoder::BitrateReduceSettings`：滤镜图只关心源/输出分辨率与
/// 缩放滤镜串，调用方从自己的设置里取出这两项即可。帧率不参与——滤镜图不做
/// 重采样，帧的对应关系由样本编码的 `-fps_mode passthrough` 保证。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoSpec<'a> {
    /// 源视频分辨率。
    pub source_resolution: Resolution,
    /// 输出（降规格后）分辨率。
    pub output_resolution: Resolution,
    /// 与样本编码同源的滤镜链（`BitrateReduceSettings::video_filter`）。
    pub filter: Option<&'a str>,
}

static VMAF_THREADS: LazyLock<usize> =
    LazyLock::new(|| std::thread::available_parallelism().map_or(1, std::num::NonZero::get));

/// VMAF 测量口径。
#[expect(
    clippy::exhaustive_enums,
    reason = "两种口径构成测量契约，新增口径必须在搜索与文档中同步定义"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum VmafMeasureMode {
    /// 同规格：参考下采样到输出规格，只衡量编码损失。
    SameSpec,
    /// 全规格：失真上采样回原始规格，衡量编码 + 降规格的总损失。
    FullSpec,
}

impl VmafMeasureMode {
    /// 口径的中文名称，用于界面与日志。
    pub fn label(self) -> &'static str {
        match self {
            Self::SameSpec => "同规格",
            Self::FullSpec => "全规格",
        }
    }
}

/// 按分辨率选择 libvmaf 模型名：4K 用 2160 模型，其余用 3d0h。
fn model(resolution: Resolution) -> &'static str {
    if resolution.pixels() >= Resolution::Uhd.pixels() {
        "vmaf_v1.0.16_1d5h_2160"
    } else {
        "vmaf_v1.0.16_3d0h"
    }
}

/// 构造 libvmaf 滤镜图；只取决于视频规格，调用方按模式各构一次即可。
///
/// **两路都不重采样**，只把时间轴起点对齐（`setpts=PTS-STARTPTS`）：
///
/// - 样本用 `-fps_mode passthrough` 编码，帧携带源片原始时间戳，libvmaf 的
///   framesync 按时间戳配对，失真帧必然对上它所来自的那一源帧。
/// - 加 `fps` 会按各自时间戳重采样：降帧场景下复制出的帧会被拿去对比相邻的
///   源帧（实测同规格 98.78 → 全规格 89.14 被压到 57.42），不是真实画质。
/// - `setpts=N/FRAME_RATE/TB` 同样不用：它在非恒定帧率链路上取不到
///   `FRAME_RATE`，会静默产出错误分数（实测 69.33 而正确值是 98.65）。
pub fn filter_graph(mode: VmafMeasureMode, spec: VideoSpec<'_>) -> String {
    let threads = *VMAF_THREADS;

    match mode {
        VmafMeasureMode::SameSpec => {
            // 失真帧是样本编码产物，已带 spec.filter；参考帧必须走同一条滤镜链
            // 才能两路同规格。不能拿目标边界分辨率硬拼 scale：
            // 等比缩小时实际输出小于目标，不放大时实际输出等于源。
            let reference_filter = match spec.filter {
                Some(filter) => format!("{filter},"),
                None => String::new(),
            };
            format!(
                "[0:v]setpts=PTS-STARTPTS[dist];\
                 [1:v]{reference_filter}setpts=PTS-STARTPTS[ref];\
                 [dist][ref]libvmaf=model=version={model}:n_threads={threads}",
                model = model(spec.output_resolution),
            )
        }
        VmafMeasureMode::FullSpec => {
            let resolution = spec.source_resolution;
            format!(
                "[0:v]scale=w={w}:h={h}:flags=lanczos,setpts=PTS-STARTPTS[dist];\
                 [1:v]setpts=PTS-STARTPTS[ref];\
                 [dist][ref]libvmaf=model=version={model}:n_threads={threads}",
                w = resolution.width(),
                h = resolution.height(),
                model = model(resolution),
            )
        }
    }
}

/// 取最后一条 `VMAF score:`：`-v info` 下它是整段测量的最终值。
pub fn parse_score(stderr_lines: &[String]) -> Option<f64> {
    stderr_lines.iter().rev().find_map(|line| {
        let (_, score) = line.split_once("VMAF score:")?;
        score
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|score| score.is_finite())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const DOWNSCALED: &str = "fps=30,scale=1920:1080:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=lanczos";

    fn reduced_spec() -> VideoSpec<'static> {
        // 4K60 → 1080p30：源与输出不同，滤镜链非空。
        VideoSpec {
            source_resolution: Resolution::Uhd,
            output_resolution: Resolution::Fhd,
            filter: Some(DOWNSCALED),
        }
    }

    #[test]
    fn the_two_modes_measure_different_resolutions() {
        // 同规格：参考帧走与样本编码相同的滤镜链（先 fps 后等比 scale），
        // 不再拿目标边界分辨率硬拼 scale；输出规格用 3d0h 模型。
        let spec = reduced_spec();
        let same_spec = filter_graph(VmafMeasureMode::SameSpec, spec);
        assert!(
            same_spec.contains(&format!("[1:v]{DOWNSCALED},setpts=PTS-STARTPTS[ref]")),
            "{same_spec}"
        );
        assert!(!same_spec.contains("scale=w="), "{same_spec}");
        assert!(same_spec.contains("vmaf_v1.0.16_3d0h"), "{same_spec}");

        // 全规格：失真帧上采样回源规格。帧的对应关系靠样本编码的
        // -fps_mode passthrough 保证，滤镜图不做任何重采样。
        let full_spec = filter_graph(VmafMeasureMode::FullSpec, spec);
        assert!(
            full_spec.contains("[0:v]scale=w=3840:h=2160:flags=lanczos,"),
            "{full_spec}"
        );
        assert!(
            full_spec.contains("[1:v]setpts=PTS-STARTPTS[ref]"),
            "{full_spec}"
        );
    }

    #[test]
    fn full_spec_never_resamples_even_when_the_frame_rate_was_reduced() {
        // 降帧（60→30）时也不加 fps：上采样会把复制出的帧拿去对比相邻源帧，
        // 实测会把全规格分数从 89.14 压到 57.42。时间戳配对由
        // -fps_mode passthrough 保证，这里锁定滤镜图层面没有任何重采样。
        let spec = reduced_spec();
        let full_spec = filter_graph(VmafMeasureMode::FullSpec, spec);
        assert!(
            !full_spec.contains("fps="),
            "降帧时也不该重采样：{full_spec}"
        );
    }

    #[test]
    fn neither_path_resamples_timestamps() {
        // 两路只平移起点：fps 会让两路选到不同的帧，
        // setpts=N/FRAME_RATE/TB 在非恒定帧率链路上会静默算错。
        let spec = reduced_spec();
        for mode in [VmafMeasureMode::SameSpec, VmafMeasureMode::FullSpec] {
            let graph = filter_graph(mode, spec);
            assert!(!graph.contains("FRAME_RATE"), "{graph}");
            assert!(graph.contains("setpts=PTS-STARTPTS"), "{graph}");
        }
    }

    #[test]
    fn same_spec_keeps_the_reference_untouched_when_nothing_is_reduced() {
        // 源小于用户目标时不放大：滤镜链为空，两路都不加 scale。
        let spec = VideoSpec {
            source_resolution: Resolution::Hd,
            output_resolution: Resolution::Hd,
            filter: None,
        };
        let graph = filter_graph(VmafMeasureMode::SameSpec, spec);
        assert!(graph.contains("[1:v]setpts=PTS-STARTPTS[ref]"), "{graph}");
        assert!(!graph.contains("scale="), "{graph}");
    }

    #[test]
    fn takes_the_last_score() {
        let lines = [
            "VMAF score: 88.50".to_owned(),
            "VMAF score: 92.25".to_owned(),
        ];
        assert_eq!(parse_score(&lines), Some(92.25));
        assert_eq!(parse_score(&["没有分数".to_owned()]), None);
        assert_eq!(parse_score(&["VMAF score: NaN".to_owned()]), None);
        assert_eq!(parse_score(&["VMAF score: inf".to_owned()]), None);
    }

    /// 尾部坏行不能掩盖前面已经打出的有效分数；空输入返回 None。
    #[test]
    fn malformed_tail_does_not_hide_an_earlier_score() {
        let lines = [
            "VMAF score: 91.20".to_owned(),
            "VMAF score: broken".to_owned(),
        ];
        assert_eq!(parse_score(&lines), Some(91.2));
        assert_eq!(parse_score(&[]), None);
    }
}
