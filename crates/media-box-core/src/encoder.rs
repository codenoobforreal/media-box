//! 分辨率 / 帧率缩减设置与 AV1 编码参数，拼接 -vf 滤镜链。

use crate::resolution::Resolution;
use crate::value::{ConstantRateFactor, EncoderPreset, FilmGrain, FrameRatePerSecond};
use std::fmt::Write;
use std::process::Command;

/// 分辨率缩减设置：用户目标分辨率（可为 None 表示跟随源）与源分辨率。
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
pub struct ResolutionDownScaling {
    user_resolution: Option<Resolution>,
    source_resolution: Resolution,
}

impl ResolutionDownScaling {
    /// 构造分辨率缩减设置。
    pub fn new(user_resolution: Option<Resolution>, source_resolution: Resolution) -> Self {
        Self {
            user_resolution,
            source_resolution,
        }
    }

    /// 实际输出分辨率。
    pub fn target_resolution(self) -> Resolution {
        self.user_resolution.unwrap_or(self.source_resolution)
    }

    fn scale_filter(self) -> Option<String> {
        let target = self.target_resolution();
        let source = self.source_resolution;

        // 宽与高分别比对：跨朝向时像素数比较会漏掉单维超限的情况
        // （如 1000x2000 对 1080p，像素更少但高度超限）。
        if source.width() <= target.width() && source.height() <= target.height() {
            return None;
        }

        // 等比缩小取更紧的一维约束即可保证另一维也不超；
        // force_original_aspect_ratio=decrease + force_divisible_by=2 由 ffmpeg
        // 处理「哪一维更紧」与 yuv420p 的偶数要求，不再依赖源/目标朝向一致。
        // 加黑边补满分辨率用pad，为了体积更小不这样做
        // scale=1920:1080:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=lanczos,pad=1920:1080:(ow-iw)/2:(oh-ih)/2
        Some(format!(
            "scale={}:{}:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=lanczos",
            target.width(),
            target.height()
        ))
    }
}

/// 帧率缩减设置：用户上限（可为 None）与源帧率。
#[derive(Debug, PartialEq, PartialOrd, Clone, Copy)]
pub struct FrameRateReduce {
    user_fps: Option<FrameRatePerSecond>,
    source_fps: FrameRatePerSecond,
}

impl FrameRateReduce {
    /// 构造帧率缩减设置。
    pub fn new(user_fps: Option<FrameRatePerSecond>, source_fps: FrameRatePerSecond) -> Self {
        Self {
            user_fps,
            source_fps,
        }
    }

    fn target_fps(self) -> Option<FrameRatePerSecond> {
        self.user_fps.filter(|fps| self.source_fps > *fps)
    }
}

/// 视频降码设置：分辨率与帧率的组合。
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct BitrateReduceSettings {
    resolution: ResolutionDownScaling,
    frame_rate: FrameRateReduce,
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

impl BitrateReduceSettings {
    /// 构造降码设置。
    pub fn new(resolution: ResolutionDownScaling, frame_rate: FrameRateReduce) -> Self {
        Self {
            resolution,
            frame_rate,
        }
    }

    /// 源分辨率。
    pub fn input_resolution(self) -> Resolution {
        self.resolution.source_resolution
    }

    /// 实际输出分辨率：按 ffmpeg `scale` 的等比缩小语义反算，而非直接取目标边界。
    ///
    /// 用户目标大于源时 `scale_filter()` 返回 None（不放大），此时实际输出仍是源。
    /// 发生缩放时，`force_original_aspect_ratio=decrease` 按**coded 宽高比**
    /// （已实测：SAR 只改输出 SAR、不改尺寸）取更紧的一维，再由
    /// `force_divisible_by=2` 取最接近的偶数。CRF 区间与 VMAF 模型都依赖这里。
    pub fn output_resolution(self) -> Resolution {
        if self.resolution.scale_filter().is_none() {
            return self.input_resolution();
        }

        let source = self.input_resolution();
        let target = self.resolution.target_resolution();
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

    /// 源帧率。
    pub fn input_fps(self) -> FrameRatePerSecond {
        self.frame_rate.source_fps
    }

    /// 实际输出帧率。
    pub fn target_fps(self) -> FrameRatePerSecond {
        self.frame_rate.target_fps().unwrap_or(self.input_fps())
    }

    /// 拼一个完整的 `-vf` 字符串：`fps` 在前、`scale` 在后，只分配一次。
    ///
    /// 顺序有讲究：先降帧再缩放，滤镜链更短，缩放的输入也更少。
    pub fn video_filter(self) -> Option<String> {
        let mut filter = String::new();

        if let Some(fps) = self.frame_rate.target_fps() {
            let _ = write!(filter, "fps={}", fps.as_f64());
        }

        if let Some(scale) = self.resolution.scale_filter() {
            if !filter.is_empty() {
                filter.push(',');
            }
            filter.push_str(&scale);
        }

        (!filter.is_empty()).then_some(filter)
    }

    /// 是否发生降码（分辨率或帧率至少一项被削减）。
    pub fn is_reduced(self) -> bool {
        self.resolution.scale_filter().is_some() || self.frame_rate.target_fps().is_some()
    }
}

/// AV1 编码参数：preset、CRF 与 film-grain 强度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Av1EncodeArgs {
    preset: EncoderPreset,
    crf: ConstantRateFactor,
    film_grain: FilmGrain,
}

impl Av1EncodeArgs {
    /// 构造编码参数。
    pub fn new(preset: EncoderPreset, crf: ConstantRateFactor, film_grain: FilmGrain) -> Self {
        Self {
            preset,
            crf,
            film_grain,
        }
    }

    /// 生成 -svtav1-params 的值。
    pub fn svt_av1_params(self) -> String {
        format!(
            "tune=5:keyint=-1:qp-scale-compress-strength=1:film-grain={}",
            self.film_grain.as_u8()
        )
    }

    /// 把 `-c:v … -svtav1-params …` 追加到命令行。
    pub fn apply(self, command: &mut Command) {
        command
            .args(["-c:v", "libsvtav1", "-preset"])
            .arg(self.preset.as_u8().to_string())
            .arg("-crf")
            .arg(self.crf.as_f64().to_string())
            .args(["-flags", "-cgop", "-pix_fmt", "yuv420p10le"])
            .arg("-svtav1-params")
            .arg(self.svt_av1_params());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fps(value: f64) -> FrameRatePerSecond {
        FrameRatePerSecond::new(value).expect("测试帧率必须合法")
    }

    fn settings(
        user_resolution: Option<Resolution>,
        user_fps: Option<f64>,
        source_resolution: Resolution,
        source_fps: f64,
    ) -> BitrateReduceSettings {
        BitrateReduceSettings::new(
            ResolutionDownScaling::new(user_resolution, source_resolution),
            FrameRateReduce::new(user_fps.map(fps), fps(source_fps)),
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

        // 16:9 横屏源 → 竖屏目标：宽先到界，1080/1.7778 = 607.5 → 608。
        let cross = settings(Some(Resolution::Vfhd), None, Resolution::Uhd, 24.0);
        assert_eq!(
            cross.output_resolution(),
            Resolution::new(1080, 608).unwrap()
        );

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
        // scale_filter() 返回 None，实际输出就是源尺寸，不做无谓的放大/重采样。
        // 显示面积由 SAR 4:3 补足到 1080p，由 CRF 区间分档那一侧处理。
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

        let portrait = settings(Some(Resolution::Vfhd), None, Resolution::Vuhd, 24.0);
        let filter = portrait.video_filter().expect("竖屏也要缩放");
        assert!(
            filter.contains("scale=1080:1920:force_original_aspect_ratio=decrease"),
            "{filter}"
        );

        // 跨朝向：横屏源 + 竖屏目标，宽高都必须被约束住。
        let cross = settings(Some(Resolution::Vfhd), None, Resolution::Uhd, 24.0);
        let filter = cross.video_filter().expect("跨朝向也要缩放");
        assert!(
            filter.contains("scale=1080:1920:force_original_aspect_ratio=decrease"),
            "{filter}"
        );

        // 像素更少但单维超限：也必须缩放。
        let thin = settings(
            Some(Resolution::Fhd),
            None,
            Resolution::new(1000, 2000).unwrap(),
            24.0,
        );
        assert!(thin.video_filter().is_some(), "高度 2000 超 1080，必须缩放");

        // 源帧率本就更低时不该降帧。
        assert_eq!(
            settings(None, Some(30.0), Resolution::Fhd, 24.0).video_filter(),
            None
        );
    }
}
