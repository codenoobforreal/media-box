//! AV1 编码参数与关键帧策略（GOP 模式）。

use crate::value::{ConstantRateFactor, EncoderPreset, FilmGrain};
use std::process::Command;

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
