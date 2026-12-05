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

    /// 按源朝向旋转后的目标框：`-r` 的两个值按「主维度x次维度」解释，
    /// 目标框朝向自动跟随源，避免跨朝向时把画面缩得过小。
    ///
    /// 竖屏源 + 横屏目标（如 1440x2560 配 1280x720）→ 目标框转为 720x1280；
    /// 横屏源 + 竖屏目标对称处理；源或目标为正方形时不交换（交换是恒等变换）。
    ///
    /// 旋转后目标框仍是**双边约束**：不仅主维度受大值约束，次维度也受小值约束。
    /// 近正方形源（次维度超过小值）仍会缩放，如 800x900 竖屏配 720p → 720x810。
    fn oriented_target(self) -> Resolution {
        let target = self.target_resolution();
        let source = self.source_resolution;

        let source_is_portrait = source.height() > source.width();
        let source_is_landscape = source.width() > source.height();
        let target_is_portrait = target.height() > target.width();
        let target_is_landscape = target.width() > target.height();

        let cross_orientation = (source_is_portrait && target_is_landscape)
            || (source_is_landscape && target_is_portrait);
        if cross_orientation {
            // target 的宽高都来自合法 Resolution，不可能为 0，new 不会返回 Err；
            // unwrap_or 仅为保持函数总性，实际不可达。
            Resolution::new(target.height(), target.width()).unwrap_or(target)
        } else {
            target
        }
    }

    fn scale_filter(self) -> Option<String> {
        let target = self.oriented_target();
        let source = self.source_resolution;

        // 宽与高分别比对：像素数比较会漏掉单维超限的情况
        // （如 1000x2000 对 720x1280 框，像素更少但高度超限）。
        if source.width() <= target.width() && source.height() <= target.height() {
            return None;
        }

        // 目标框朝向已随源旋转，框内只需处理非同宽高比的等比缩小：
        // force_original_aspect_ratio=decrease + force_divisible_by=2 由 ffmpeg
        // 处理「哪一维更紧」与 yuv420p 的偶数要求。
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
    /// 发生缩放时，目标框先按源朝向旋转（见 [`ResolutionDownScaling::oriented_target`]），
    /// 再由 `force_original_aspect_ratio=decrease` 按**coded 宽高比**
    /// （已实测：SAR 只改输出 SAR、不改尺寸）取更紧的一维，
    /// 最后由 `force_divisible_by=2` 取最接近的偶数。CRF 区间与 VMAF 模型都依赖这里。
    pub fn output_resolution(self) -> Resolution {
        if self.resolution.scale_filter().is_none() {
            return self.input_resolution();
        }

        let source = self.input_resolution();
        let target = self.resolution.oriented_target();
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

/// 关键帧策略（GOP 模式）：决定关键帧间隔与 GOP 开闭。
///
/// | 模式 | 关键帧间隔 | GOP | 适用场景 |
/// |---|---|---|---|
/// | `Archive` | 无限（仅切镜处插 I 帧） | open | 本地存档、自用观看 |
/// | `Edit` | 1 秒 | closed | 二次剪辑（剪切点密度） |
/// | `Stream` | 2 秒 | closed | 流媒体分发（HLS/DASH 对齐惯例） |
/// | `Vod` | SVT-AV1 自动（约 5 秒上限） | closed | 网络点播 |
///
/// 周期模式走 ffmpeg 的默认 `+cgop`（closed GOP）与 `-g <帧数>`；
/// `keyint` 不再写入 `-svtav1-params`，否则会覆盖 `-g`（svtav1-params
/// 在 avctx 参数之后解析，总是最后生效）。
#[expect(
    clippy::exhaustive_enums,
    reason = "模式集合封闭，新增模式应强制所有 match 分支同步更新"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GopMode {
    /// 无限 GOP + open GOP：体积最优，seek 与容错能力弱，只适合本地播放。
    #[default]
    Archive,
    /// 1 秒周期关键帧 + closed GOP：剪辑友好，体积略增。
    Edit,
    /// 2 秒周期关键帧 + closed GOP：流媒体分发惯例。
    Stream,
    /// 不设周期，沿用 SVT-AV1 自动模式（`--keyint -2`，约 5 秒上限）+ closed GOP。
    Vod,
}

impl GopMode {
    /// 终端展示文案。
    pub fn label(self) -> &'static str {
        match self {
            Self::Archive => "无限（存档）",
            Self::Edit => "1 秒",
            Self::Stream => "2 秒",
            Self::Vod => "自动（约 5 秒）",
        }
    }

    /// 周期关键帧间隔（秒）；`None` 表示不设固定周期。
    fn interval_secs(self) -> Option<f64> {
        match self {
            Self::Archive | Self::Vod => None,
            Self::Edit => Some(1.0),
            Self::Stream => Some(2.0),
        }
    }
}

/// GOP 模式字符串解析失败。
#[expect(
    clippy::exhaustive_enums,
    reason = "错误类型仅供本工作区内的二进制匹配，新增变体会在编译期暴露"
)]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GopModeError {
    /// 未知的模式名。
    #[error("无效的 GOP 模式 “{0}”，可选 archive / edit / stream / vod")]
    Unknown(String),
}

impl std::str::FromStr for GopMode {
    type Err = GopModeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "archive" => Ok(Self::Archive),
            "edit" => Ok(Self::Edit),
            "stream" => Ok(Self::Stream),
            "vod" => Ok(Self::Vod),
            _ => Err(GopModeError::Unknown(s.to_owned())),
        }
    }
}

/// 按 ffmpeg `-g`（单位帧）换算周期关键帧帧数：`round(间隔秒数 × 输出帧率)`。
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "间隔 × 帧率四舍五入后必为小正数，f64 → u32 不截断也不丢符号"
)]
fn gop_frames(interval_secs: f64, target_fps: f64) -> u32 {
    ((interval_secs * target_fps).round().max(1.0)) as u32
}

/// AV1 编码参数：preset、CRF、film-grain 强度与关键帧策略。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Av1EncodeArgs {
    preset: EncoderPreset,
    crf: ConstantRateFactor,
    film_grain: FilmGrain,
    gop: GopMode,
    /// 输出帧率，周期模式换算 `-g` 帧数用；仅由 [`with_gop`](Self::with_gop) 写入。
    target_fps: f64,
}

impl Av1EncodeArgs {
    /// 构造编码参数；GOP 默认存档模式（`Archive`），可用 [`with_gop`](Self::with_gop) 覆盖。
    ///
    /// 周期模式的帧数在 `apply` 时按 `target_fps` 现算，`gop` 与帧数不存在
    /// 各自独立存储导致的漂移：`new` 保留存档默认值，`target_fps` 的占位 0.0
    /// 不会被任何路径消费。
    pub fn new(preset: EncoderPreset, crf: ConstantRateFactor, film_grain: FilmGrain) -> Self {
        Self {
            preset,
            crf,
            film_grain,
            gop: GopMode::default(),
            target_fps: 0.0,
        }
    }

    /// 指定关键帧策略；周期模式按输出帧率换算 `-g` 帧数。
    #[must_use]
    pub fn with_gop(mut self, gop: GopMode, target_fps: f64) -> Self {
        self.gop = gop;
        self.target_fps = target_fps;
        self
    }

    /// 生成 -svtav1-params 的值。
    ///
    /// 只在存档模式写 `keyint=-1`：周期模式靠 `-g`，自动模式靠 SVT-AV1
    /// 库默认（`--keyint -2`）；写进来反而会覆盖 `-g` 或把自动模式变成无限 GOP。
    pub fn svt_av1_params(self) -> String {
        let keyint = match self.gop {
            GopMode::Archive => "keyint=-1:",
            GopMode::Edit | GopMode::Stream | GopMode::Vod => "",
        };
        format!(
            "tune=5:{keyint}qp-scale-compress-strength=1:film-grain={}",
            self.film_grain.as_u8()
        )
    }

    /// 把 `-c:v … -svtav1-params …` 追加到命令行。
    pub fn apply(self, command: &mut Command) {
        command
            .args(["-c:v", "libsvtav1", "-preset"])
            .arg(self.preset.as_u8().to_string())
            .arg("-crf")
            .arg(self.crf.as_f64().to_string());

        match self.gop {
            // 存档模式：去掉 ffmpeg 默认的 +cgop → open GOP；周期/自动模式保留
            // 默认 closed GOP，只补周期帧数（自动模式连 -g 也不需要）。
            GopMode::Archive => {
                command.args(["-flags", "-cgop"]);
            }
            // 帧数在此处从 gop 现算：单一事实源，None 仅对应「无周期」的
            // 模式语义，不存在「周期模式却没算出帧数」的静默回退。
            GopMode::Edit | GopMode::Stream => {
                if let Some(secs) = self.gop.interval_secs() {
                    command
                        .arg("-g")
                        .arg(gop_frames(secs, self.target_fps).to_string());
                }
            }
            GopMode::Vod => {}
        }

        command
            .args(["-pix_fmt", "yuv420p10le"])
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

    fn encode_args_lines(gop: GopMode, target_fps: f64) -> Vec<String> {
        let args = Av1EncodeArgs::new(
            EncoderPreset::new(4).unwrap(),
            ConstantRateFactor::new(28.0).unwrap(),
            FilmGrain::new(5).unwrap(),
        )
        .with_gop(gop, target_fps);

        let mut command = Command::new("ffmpeg");
        args.apply(&mut command);
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn archive_mode_keeps_infinite_gop_and_open_flags() {
        let args = encode_args_lines(GopMode::Archive, 30.0);

        assert!(args.windows(2).any(|pair| pair == ["-flags", "-cgop"]));
        assert!(
            !args.iter().any(|arg| arg == "-g"),
            "存档模式不该有周期关键帧"
        );
        let params = args
            .iter()
            .skip_while(|arg| arg != &"-svtav1-params")
            .nth(1)
            .expect("应带 svtav1-params");
        assert_eq!(
            params,
            "tune=5:keyint=-1:qp-scale-compress-strength=1:film-grain=5"
        );
    }

    #[test]
    fn periodic_modes_set_g_in_frames_and_closed_gop() {
        for (mode, target_fps, expected_g) in [
            (GopMode::Edit, 30.0, "30"),
            (GopMode::Edit, 23.976, "24"),
            (GopMode::Stream, 30.0, "60"),
            (GopMode::Stream, 23.976, "48"),
        ] {
            let args = encode_args_lines(mode, target_fps);

            let g = args.iter().position(|arg| arg == "-g").map_or_else(
                || panic!("{mode:?} 应带 -g"),
                |index| args[index + 1].clone(),
            );
            assert_eq!(g, expected_g, "{mode:?} @ {target_fps}");
            assert!(
                !args.windows(2).any(|pair| pair == ["-flags", "-cgop"]),
                "{mode:?} 应保留 ffmpeg 默认 +cgop（closed GOP）"
            );
            let params = args
                .iter()
                .skip_while(|arg| arg != &"-svtav1-params")
                .nth(1)
                .expect("应带 svtav1-params");
            assert_eq!(
                params, "tune=5:qp-scale-compress-strength=1:film-grain=5",
                "{mode:?} 的 svtav1-params 不能带 keyint，否则覆盖 -g"
            );
        }
    }

    #[test]
    fn vod_mode_relies_on_svt_av1_auto_keyint() {
        let args = encode_args_lines(GopMode::Vod, 30.0);

        assert!(
            !args.iter().any(|arg| arg == "-g"),
            "自动模式沿用 SVT-AV1 的约 5 秒默认"
        );
        assert!(
            !args.windows(2).any(|pair| pair == ["-flags", "-cgop"]),
            "点播模式应是 closed GOP"
        );
        let params = args
            .iter()
            .skip_while(|arg| arg != &"-svtav1-params")
            .nth(1)
            .expect("应带 svtav1-params");
        assert_eq!(params, "tune=5:qp-scale-compress-strength=1:film-grain=5");
    }

    #[test]
    fn parses_gop_mode_strings() {
        assert_eq!("archive".parse::<GopMode>(), Ok(GopMode::Archive));
        assert_eq!("edit".parse::<GopMode>(), Ok(GopMode::Edit));
        assert_eq!("stream".parse::<GopMode>(), Ok(GopMode::Stream));
        assert_eq!("vod".parse::<GopMode>(), Ok(GopMode::Vod));
        // 裸帧数不是合法模式，错误类型与仓库其余解析一致。
        assert_eq!(
            "60".parse::<GopMode>(),
            Err(GopModeError::Unknown("60".to_owned()))
        );
    }
}
