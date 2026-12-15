//! 输出规格：由源元数据与用户上限解出输出分辨率、滤镜链、目标帧率与显示像素。

use crate::probe::SourceMeta;
use crate::resolution::Resolution;
use crate::value::FrameRatePerSecond;
use std::fmt::Write as _;

/// 输出规格：一次压缩的输出侧几何与帧率事实，几何部分同时供 VMAF 滤镜图与编码消费。
///
/// 构造时一次性算完：输出分辨率、按 ffmpeg `scale` 语义反算的实际帧尺寸、缩放目标框、
/// 降帧结果与显示面积像素；`video_filter()` 只是把这些事实拼成滤镜串。
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct OutputSpec {
    source_resolution: Resolution,
    output_resolution: Resolution,
    /// 发生缩放时的目标框（已按源朝向旋转）；未缩放时为 `None`。
    scale_target: Option<Resolution>,
    source_fps: FrameRatePerSecond,
    /// 实际生效的降帧上限；未降帧时为 `None`。
    reduced_fps: Option<FrameRatePerSecond>,
    /// 按源 SAR 折算后的输出显示面积像素。
    display_pixels: u32,
    /// 按源 SAR 折算后的源显示面积像素（全规格模型档位用）。
    source_display_pixels: u32,
}

/// 按 `force_divisible_by=2` 的语义取最接近的偶数像素尺寸。
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "先夹到 2..=65534 的偶数区间，f64 → u16 不截断也不丢符号"
)]
fn even_dimension(value: f64) -> u16 {
    let even = (value / 2.0).round() * 2.0;
    if !even.is_finite() || even < 2.0 {
        return 2;
    }
    if even > f64::from(u16::MAX - 1) {
        return u16::MAX - 1;
    }
    even as u16
}

/// 显示面积像素：输出宽 × 高 × SAR（四舍五入），与 CRF 区间分档、VMAF 模型档位同尺。
fn display_pixels(resolution: Resolution, sample_aspect_ratio: Option<(u16, u16)>) -> u32 {
    let Some((numerator, denominator)) = sample_aspect_ratio else {
        return resolution.pixels();
    };
    if denominator == 0 {
        return resolution.pixels();
    }

    let scaled =
        u64::from(resolution.width()) * u64::from(resolution.height()) * u64::from(numerator);
    // 四舍五入而非整除截断：截断可能把面积切到下一档档位。
    let rounded = (scaled + u64::from(denominator) / 2) / u64::from(denominator);
    u32::try_from(rounded).unwrap_or(u32::MAX)
}

/// 按源朝向旋转后的目标框：`-r` 的两个值按「主维度x次维度」解释，
/// 目标框朝向自动跟随源，避免跨朝向时把画面缩得过小。
///
/// 竖屏源 + 横屏目标（如 1440x2560 配 1280x720）→ 目标框转为 720x1280；
/// 横屏源 + 竖屏目标对称处理；源或目标为正方形时不交换（交换是恒等变换）。
///
/// 旋转后目标框仍是**双边约束**：不仅主维度受大值约束，次维度也受小值约束。
/// 近正方形源（次维度超过小值）仍会缩放，如 800x900 竖屏配 720p → 720x810。
fn oriented_target(source: Resolution, target: Resolution) -> Resolution {
    let source_is_portrait = source.height() > source.width();
    let source_is_landscape = source.width() > source.height();
    let target_is_portrait = target.height() > target.width();
    let target_is_landscape = target.width() > target.height();

    let cross_orientation =
        (source_is_portrait && target_is_landscape) || (source_is_landscape && target_is_portrait);
    if cross_orientation {
        // target 的宽高都来自合法 Resolution，不可能为 0，new 不会返回 Err；
        // unwrap_or 仅为保持函数总性，实际不可达。
        Resolution::new(target.height(), target.width()).unwrap_or(target)
    } else {
        target
    }
}

/// 源是否已落在目标框内（宽高分别比对；像素数比较会漏掉单维超限的情况）。
fn fits(source: Resolution, target: Resolution) -> bool {
    source.width() <= target.width() && source.height() <= target.height()
}

/// 按 ffmpeg `scale` 的等比缩小语义反算实际输出分辨率。
///
/// `force_original_aspect_ratio=decrease` 按 coded 宽高比取更紧的一维，
/// `force_divisible_by=2` 取最接近的偶数。SAR 只改输出 SAR、不改尺寸。
fn scaled_output_resolution(source: Resolution, target: Resolution) -> Resolution {
    let source_ar = f64::from(source.width()) / f64::from(source.height());
    let target_ar = f64::from(target.width()) / f64::from(target.height());

    // 等比缩小取更紧的一维：coded AR 大于目标时宽先到界，否则高先到界。
    let (width, height) = if source_ar > target_ar {
        (
            target.width(),
            even_dimension(f64::from(target.width()) / source_ar),
        )
    } else {
        (
            even_dimension(f64::from(target.height()) * source_ar),
            target.height(),
        )
    };

    Resolution::new(width, height).unwrap_or(target)
}

impl OutputSpec {
    /// 由源元数据与用户上限解出输出规格。
    pub fn resolve(
        meta: SourceMeta,
        resolution: Option<Resolution>,
        fps: Option<FrameRatePerSecond>,
    ) -> Self {
        let source_resolution = meta.resolution();
        let sample_aspect_ratio = meta.sample_aspect_ratio();
        let source_fps = meta.fps();

        let desired = resolution.unwrap_or(source_resolution);
        let target = oriented_target(source_resolution, desired);
        let scale_target = (!fits(source_resolution, target)).then_some(target);
        let output_resolution = match scale_target {
            Some(target) => scaled_output_resolution(source_resolution, target),
            None => source_resolution,
        };
        let reduced_fps = fps.filter(|limit| source_fps > *limit);

        Self {
            source_resolution,
            output_resolution,
            scale_target,
            source_fps,
            reduced_fps,
            display_pixels: display_pixels(output_resolution, sample_aspect_ratio),
            source_display_pixels: display_pixels(source_resolution, sample_aspect_ratio),
        }
    }

    /// 源分辨率（已应用旋转）。
    pub fn input_resolution(self) -> Resolution {
        self.source_resolution
    }

    /// 实际输出分辨率（按 ffmpeg `scale` 等比缩小语义反算，而非直接取目标边界）。
    ///
    /// 用户目标大于源时不放大，实际输出仍是源；发生缩放时按 coded 宽高比取更紧的一维，
    /// 再由 `force_divisible_by=2` 取最接近的偶数。CRF 区间与 VMAF 模型都依赖这里。
    pub fn output_resolution(self) -> Resolution {
        self.output_resolution
    }

    /// 实际输出帧率（未降帧时为源帧率）。
    pub fn target_fps(self) -> FrameRatePerSecond {
        self.reduced_fps.unwrap_or(self.source_fps)
    }

    /// 源帧率。
    pub fn input_fps(self) -> FrameRatePerSecond {
        self.source_fps
    }

    /// 拼一个完整的 `-vf` 字符串：`fps` 在前、`scale` 在后，只分配一次。
    ///
    /// 顺序有讲究：先降帧再缩放，滤镜链更短，缩放的输入也更少。
    pub fn video_filter(self) -> Option<String> {
        let mut filter = String::new();

        if let Some(fps) = self.reduced_fps {
            let _ = write!(filter, "fps={}", fps.as_f64());
        }

        if let Some(target) = self.scale_target {
            if !filter.is_empty() {
                filter.push(',');
            }
            // 目标框朝向已随源旋转，框内只需处理非同宽高比的等比缩小：
            // force_original_aspect_ratio=decrease + force_divisible_by=2 由 ffmpeg
            // 处理「哪一维更紧」与 yuv420p 的偶数要求。
            // 加黑边补满分辨率用pad，为了体积更小不这样做
            // scale=1920:1080:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=lanczos
            let _ = write!(
                filter,
                "scale={}:{}:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=lanczos",
                target.width(),
                target.height()
            );
        }

        (!filter.is_empty()).then_some(filter)
    }

    /// 是否发生降码（分辨率或帧率至少一项被削减）。
    pub fn is_reduced(self) -> bool {
        self.scale_target.is_some() || self.reduced_fps.is_some()
    }

    /// 输出规格的显示面积像素（输出分辨率 × 源 SAR）。
    pub fn display_pixels(self) -> u32 {
        self.display_pixels
    }

    /// 源视频的显示面积像素（源分辨率 × 源 SAR），供全规格口径取 VMAF 模型档位。
    pub fn source_display_pixels(self) -> u32 {
        self.source_display_pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::byte_size::ByteSize;
    use crate::value::FrameRatePerSecond;
    use std::time::Duration;

    fn fps(value: f64) -> FrameRatePerSecond {
        FrameRatePerSecond::new(value).expect("测试帧率必须合法")
    }

    fn meta(resolution: Resolution, sar: Option<(u16, u16)>, source_fps: f64) -> SourceMeta {
        SourceMeta::new(
            resolution,
            sar,
            fps(source_fps),
            Duration::ZERO,
            ByteSize::b(0),
        )
    }

    fn settings(
        user_resolution: Option<Resolution>,
        user_fps: Option<f64>,
        source_resolution: Resolution,
        source_fps: f64,
    ) -> OutputSpec {
        OutputSpec::resolve(
            meta(source_resolution, None, source_fps),
            user_resolution,
            user_fps.map(fps),
        )
    }

    #[test]
    fn keeps_the_source_when_it_already_fits() {
        assert_eq!(
            settings(None, None, Resolution::Fhd, 24.0).video_filter(),
            None,
            "没有可削减项时不应加滤镜"
        );
        assert_eq!(
            settings(Some(Resolution::Uhd), None, Resolution::Fhd, 24.0).video_filter(),
            None,
            "目标比源大时不应放大"
        );

        // 不放大时实际输出仍是源，不能把用户目标当作输出分辨率。
        assert_eq!(
            settings(Some(Resolution::Uhd), None, Resolution::Fhd, 24.0).output_resolution(),
            Resolution::Fhd
        );
        assert_eq!(
            settings(None, None, Resolution::Fhd, 24.0).output_resolution(),
            Resolution::Fhd
        );
        // 真实下采样时取目标；16:9 恰好整除，仍是标准 Fhd。
        assert_eq!(
            settings(Some(Resolution::Fhd), None, Resolution::Uhd, 24.0).output_resolution(),
            Resolution::Fhd
        );
    }

    #[test]
    fn actual_output_resolution_follows_coded_aspect_ratio() {
        // DCI 4K (4096x2160) → 720p：宽先到界，高按 coded AR 算出 675 再取偶数 676。
        let dci = settings(
            Some(Resolution::Hd),
            None,
            Resolution::new(4096, 2160).unwrap(),
            24.0,
        );
        assert_eq!(dci.output_resolution(), Resolution::new(1280, 676).unwrap());

        // 16:9 横屏源 + 竖屏目标：目标框随源旋转为 1920x1080，等比 16:9 正好整除。
        let cross = settings(Some(Resolution::Vfhd), None, Resolution::Uhd, 24.0);
        assert_eq!(cross.output_resolution(), Resolution::Fhd);

        // 4:3 源 → 720p 目标：高先到界，720 × (1440/1080) = 960。
        let anamorphic = settings(
            Some(Resolution::Hd),
            None,
            Resolution::new(1440, 1080).unwrap(),
            24.0,
        );
        assert_eq!(
            anamorphic.output_resolution(),
            Resolution::new(960, 720).unwrap()
        );
    }

    #[test]
    fn a_source_that_fits_the_target_box_is_not_scaled() {
        // 1440x1080 的 coded 尺寸落在 1920x1080 目标框内：两个维度都不超限，
        // 不缩放，实际输出就是源尺寸，不做无谓的放大/重采样。
        // 显示面积由 SAR 4:3 补足到 1080p，由显示像素那一侧处理。
        let fits = settings(
            Some(Resolution::Fhd),
            None,
            Resolution::new(1440, 1080).unwrap(),
            24.0,
        );
        assert_eq!(
            fits.output_resolution(),
            Resolution::new(1440, 1080).unwrap()
        );
        assert!(fits.video_filter().is_none(), "不该加缩放滤镜");
    }

    #[test]
    fn reduces_only_the_dimensions_that_exceed_the_limit() {
        let landscape = settings(Some(Resolution::Fhd), Some(30.0), Resolution::Uhd, 60.0);
        let filter = landscape.video_filter().expect("应生成滤镜");
        assert!(filter.contains("fps=30"), "{filter}");
        assert!(
            filter.contains("scale=1920:1080:force_original_aspect_ratio=decrease"),
            "{filter}"
        );
        assert_eq!(landscape.output_resolution(), Resolution::Fhd);
        assert_eq!(landscape.target_fps(), fps(30.0));

        let portrait = settings(Some(Resolution::Vfhd), None, Resolution::Vuhd, 24.0);
        let filter = portrait.video_filter().expect("竖屏也要缩放");
        assert!(
            filter.contains("scale=1080:1920:force_original_aspect_ratio=decrease"),
            "{filter}"
        );

        // 跨朝向：横屏源 + 竖屏目标，目标框随源旋转为 1920x1080。
        let cross = settings(Some(Resolution::Vfhd), None, Resolution::Uhd, 24.0);
        let filter = cross.video_filter().expect("跨朝向也要缩放");
        assert!(
            filter.contains("scale=1920:1080:force_original_aspect_ratio=decrease"),
            "{filter}"
        );

        // 像素更少但单维超限：也必须缩放。
        // 竖屏 1000x2000 + 1080p 横屏目标：框转为 1080x1920，等比 0.5 → 960x1920。
        let thin = settings(
            Some(Resolution::Fhd),
            None,
            Resolution::new(1000, 2000).unwrap(),
            24.0,
        );
        let filter = thin.video_filter().expect("高度 2000 超框，必须缩放");
        assert!(
            filter.contains("scale=1080:1920:force_original_aspect_ratio=decrease"),
            "{filter}"
        );
        assert_eq!(
            thin.output_resolution(),
            Resolution::new(960, 1920).unwrap()
        );

        // 源帧率本就更低时不该降帧。
        assert_eq!(
            settings(None, Some(30.0), Resolution::Fhd, 24.0).video_filter(),
            None
        );
    }

    #[test]
    fn target_box_orientation_follows_the_source() {
        // 竖屏 2K + 横屏目标 `-r 1280x720`：框随源转为 720x1280，9:16 正好整除。
        let portrait = settings(Some(Resolution::Hd), None, Resolution::Vqhd, 24.0);
        let filter = portrait.video_filter().expect("竖屏源也要缩放");
        assert!(
            filter.contains("scale=720:1280:force_original_aspect_ratio=decrease"),
            "{filter}"
        );
        assert_eq!(portrait.output_resolution(), Resolution::Vhd);

        // 4:3 竖屏源：框转 720x1280 后宽先到界，高按 coded AR 算出 959.7 → 960。
        let portrait_4x3 = settings(
            Some(Resolution::Hd),
            None,
            Resolution::new(1000, 1333).unwrap(),
            24.0,
        );
        assert_eq!(
            portrait_4x3.output_resolution(),
            Resolution::new(720, 960).unwrap()
        );

        // 源落在旋转后的目标框内：不缩放，输出仍是源。
        // （旋转前 800x1000 对 1920x1080 会缩到 576x720，旋转后无需处理。）
        let fits_rotated = settings(
            Some(Resolution::Fhd),
            None,
            Resolution::new(800, 1000).unwrap(),
            24.0,
        );
        assert_eq!(
            fits_rotated.output_resolution(),
            Resolution::new(800, 1000).unwrap()
        );
        assert!(fits_rotated.video_filter().is_none(), "不该加缩放滤镜");

        // 正方形源不交换目标框：`-r 1080x1920` 原样生效，等比 1:1 → 1080x1080。
        let square = settings(
            Some(Resolution::Vfhd),
            None,
            Resolution::new(3000, 3000).unwrap(),
            24.0,
        );
        assert_eq!(
            square.output_resolution(),
            Resolution::new(1080, 1080).unwrap()
        );

        // 旋转后的目标框是双边约束：近正方形竖屏源的次维度（800）超过
        // 小值边（720），主维度虽然远小于 1280，仍要缩放 → 720x810。
        let near_square = settings(
            Some(Resolution::Hd),
            None,
            Resolution::new(800, 900).unwrap(),
            24.0,
        );
        assert_eq!(
            near_square.output_resolution(),
            Resolution::new(720, 810).unwrap()
        );
    }

    #[test]
    fn display_pixels_apply_sample_aspect_ratio() {
        // 变形 4K：coded 2880x2160 + SAR 4:3 = 显示 3840x2160，显示面积达到 4K 档。
        let anamorphic_4k = OutputSpec::resolve(
            meta(Resolution::new(2880, 2160).unwrap(), Some((4, 3)), 24.0),
            None,
            None,
        );
        assert_eq!(
            anamorphic_4k.output_resolution(),
            Resolution::new(2880, 2160).unwrap()
        );
        assert_eq!(anamorphic_4k.display_pixels(), Resolution::Uhd.pixels());
        assert_eq!(
            anamorphic_4k.source_display_pixels(),
            Resolution::Uhd.pixels()
        );

        // 同为 4:3 变形源降到 1080p 框：coded 1440x1080，显示面积正好 1080p 档。
        let scaled = OutputSpec::resolve(
            meta(Resolution::new(2880, 2160).unwrap(), Some((4, 3)), 24.0),
            Some(Resolution::Fhd),
            None,
        );
        assert_eq!(
            scaled.output_resolution(),
            Resolution::new(1440, 1080).unwrap()
        );
        assert_eq!(scaled.display_pixels(), Resolution::Fhd.pixels());

        // 方形像素源：显示像素就是分辨率像素。
        let square = settings(None, None, Resolution::Fhd, 24.0);
        assert_eq!(square.display_pixels(), Resolution::Fhd.pixels());
        assert_eq!(square.source_display_pixels(), Resolution::Fhd.pixels());
    }

    #[test]
    fn is_reduced_covers_both_resolution_and_frame_rate() {
        assert!(!settings(None, None, Resolution::Fhd, 24.0).is_reduced());
        assert!(
            settings(Some(Resolution::Fhd), None, Resolution::Uhd, 24.0).is_reduced(),
            "仅降分辨率也算降码"
        );
        assert!(
            settings(None, Some(30.0), Resolution::Fhd, 60.0).is_reduced(),
            "仅降帧也算降码"
        );
        assert!(
            !settings(None, Some(30.0), Resolution::Fhd, 24.0).is_reduced(),
            "源帧率低于上限时上限不生效"
        );
    }
}
