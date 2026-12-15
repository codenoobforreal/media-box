//! 用 ffprobe 读取源视频的分辨率、帧率、时长与体积。

use crate::byte_size::ByteSize;
use crate::interrupter::Canceller;
use crate::process::{self, Stream};
use crate::resolution::Resolution;
use crate::value::FrameRatePerSecond;
use anyhow::{Context, Result, anyhow, bail};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// 源视频的元数据：分辨率、帧率、时长与体积。
///
/// `resolution` 是**显示**分辨率： rotated 90°/270° 的素材已按 ffmpeg 解码后的
/// 朝向交换宽高；`sample_aspect_ratio` 是与之配套的像素宽高比（同样已随旋转取倒数）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SourceMeta {
    resolution: Resolution,
    sample_aspect_ratio: Option<(u16, u16)>,
    fps: FrameRatePerSecond,
    duration: Duration,
    size: ByteSize,
}

impl SourceMeta {
    /// 由各字段直接构造。
    pub fn new(
        resolution: Resolution,
        sample_aspect_ratio: Option<(u16, u16)>,
        fps: FrameRatePerSecond,
        duration: Duration,
        size: ByteSize,
    ) -> Self {
        Self {
            resolution,
            sample_aspect_ratio,
            fps,
            duration,
            size,
        }
    }

    /// 显示分辨率（已应用旋转矩阵）。
    pub fn resolution(self) -> Resolution {
        self.resolution
    }

    /// 像素宽高比 `(宽, 高)`；方形像素或未报告时为 `None`。
    pub fn sample_aspect_ratio(self) -> Option<(u16, u16)> {
        self.sample_aspect_ratio
    }

    /// 平均帧率。
    pub fn fps(self) -> FrameRatePerSecond {
        self.fps
    }

    /// 时长。
    pub fn duration(self) -> Duration {
        self.duration
    }

    /// 文件体积。
    pub fn size(self) -> ByteSize {
        self.size
    }
}

/// 用 ffprobe 读取源视频元数据。
///
/// # Errors
///
/// ffprobe 不可用、进程失败或缺少必需字段（width / height / size / 帧率）时返回错误。
pub fn read_metadata(path: &Path, canceller: &Canceller) -> Result<SourceMeta> {
    let mut raw = ProbeRaw::default();
    let output = process::run(probe_command(path), canceller, |stream, line| {
        if stream == Stream::Stdout {
            raw.absorb(line);
        }
    })?;

    if !output.success() {
        return Err(anyhow::Error::new(output.failure())).context("读取视频元数据失败");
    }

    raw.finish()
}

fn probe_command(path: &Path) -> Command {
    let mut command = Command::new("ffprobe");
    command
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,sample_aspect_ratio,r_frame_rate,avg_frame_rate",
            "-show_entries",
            "stream_side_data=rotation",
            "-show_entries",
            "stream_tags=rotate",
            "-show_entries",
            "format=duration,size",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(path);
    command
}

#[derive(Debug, Default)]
struct ProbeRaw {
    width: Option<u16>,
    height: Option<u16>,
    sample_aspect_ratio: Option<(u16, u16)>,
    /// 显示矩阵角度（度）；只取 0/90/180/270 的语义，故存整数。
    rotation: Option<i16>,
    /// 旧式 `rotate` 流标签（度）；部分容器只给标签不给显示矩阵。
    tag_rotation: Option<i16>,
    avg_frame_rate: Option<f64>,
    avg_frame_rate_error: Option<String>,
    r_frame_rate: Option<f64>,
    r_frame_rate_error: Option<String>,
    duration_secs: Option<f64>,
    size_bytes: Option<u64>,
}

impl ProbeRaw {
    fn absorb(&mut self, line: &str) {
        let Some((key, value)) = line.trim().split_once('=') else {
            return;
        };
        let (key, value) = (key.trim(), value.trim());

        match key {
            "width" => self.width = value.parse().ok(),
            "height" => self.height = value.parse().ok(),
            "sample_aspect_ratio" => self.sample_aspect_ratio = parse_sar(value),
            "rotation" => self.rotation = parse_rotation(value),
            // 旧式 rotate 标签：ffprobe 的默认输出带 "TAG:" 前缀。
            "TAG:rotate" => self.tag_rotation = parse_rotation(value),
            "avg_frame_rate" => match parse_rate(value) {
                Ok(rate) => self.avg_frame_rate = Some(rate),
                Err(message) => self.avg_frame_rate_error = Some(message),
            },
            "r_frame_rate" => match parse_rate(value) {
                Ok(rate) => self.r_frame_rate = Some(rate),
                Err(message) => self.r_frame_rate_error = Some(message),
            },
            "duration" => {
                self.duration_secs = value
                    .parse::<f64>()
                    .ok()
                    .filter(|secs| secs.is_finite() && *secs >= 0.0);
            }
            "size" => self.size_bytes = value.parse().ok(),
            _ => {}
        }
    }

    fn finish(self) -> Result<SourceMeta> {
        let width = self.width.ok_or_else(|| anyhow!("缺少字段 width"))?;
        let height = self.height.ok_or_else(|| anyhow!("缺少字段 height"))?;
        let size = self.size_bytes.ok_or_else(|| anyhow!("缺少字段 size"))?;
        let fps = self.fps()?;

        // ffmpeg CLI 解码时默认自动应用显示矩阵：90°/270° 的素材，下游看到的
        // 帧是宽高互换的。ffprobe 报的是 coded 尺寸，这里换算成显示尺寸，
        // 否则 VMAF 的全规格 scale 目标会横竖颠倒。
        // 显示矩阵优先于旧式 rotate 标签：两者同义，矩阵是现代 ffmpeg 的正规来源。
        let rotation = self.rotation.or(self.tag_rotation);
        let quarter_turn = rotation.is_some_and(|angle| angle.rem_euclid(180) == 90);
        let (display_width, display_height) = if quarter_turn {
            (height, width)
        } else {
            (width, height)
        };
        // DAR = w/h × SAR 不随旋转改变；交换宽高后 SAR 必须取倒数。
        let sar = if quarter_turn {
            self.sample_aspect_ratio.map(|(num, den)| (den, num))
        } else {
            self.sample_aspect_ratio
        };

        Ok(SourceMeta::new(
            Resolution::new(display_width, display_height)?,
            sar,
            FrameRatePerSecond::from_probed(fps),
            self.duration_secs
                .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
                .unwrap_or(Duration::ZERO),
            ByteSize::b(size),
        ))
    }

    fn fps(&self) -> Result<f64> {
        if let Some(rate) = self.avg_frame_rate {
            return Ok(rate);
        }
        if let Some(rate) = self.r_frame_rate {
            return Ok(rate);
        }

        bail!(
            "读取帧率失败：avg_frame_rate 不可用（{}）；r_frame_rate 也不可用（{}）",
            self.avg_frame_rate_error.as_deref().unwrap_or("缺少字段"),
            self.r_frame_rate_error.as_deref().unwrap_or("缺少字段"),
        )
    }
}

/// 解析 ffprobe 的 `sample_aspect_ratio`，如 `8:9`；`1:1` 归一化为 `None`。
fn parse_sar(text: &str) -> Option<(u16, u16)> {
    let (num, den) = text.trim().split_once(':')?;
    let (num, den) = (
        num.trim().parse::<u16>().ok()?,
        den.trim().parse::<u16>().ok()?,
    );
    if num == 0 || den == 0 || num == den {
        None
    } else {
        Some((num, den))
    }
}

/// 解析 ffprobe 的 `rotation`（度），如 `90` / `-90`；非有限值忽略。
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "先 rem_euclid(360) 再 round，结果必在 0..360 的非负整数，i16 不会截断"
)]
fn parse_rotation(text: &str) -> Option<i16> {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|angle| angle.is_finite())
        .map(|angle| angle.rem_euclid(360.0).round() as i16)
}

/// 解析 ffprobe 的帧率字符串，如 `30000/1001` 或 `30`。
fn parse_rate(text: &str) -> std::result::Result<f64, String> {
    let (numerator, denominator) = text.split_once('/').unwrap_or((text, "1"));

    let parsed = || -> Option<f64> {
        let numerator: f64 = numerator.trim().parse().ok()?;
        let denominator: f64 = denominator.trim().parse().ok()?;
        (denominator != 0.0).then(|| numerator / denominator)
    };

    match parsed() {
        Some(rate) if rate.is_finite() && rate > 0.0 => Ok(rate),
        _ => Err(format!("无法从 {text} 得到有限正数")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_from(lines: &[&str]) -> ProbeRaw {
        let mut raw = ProbeRaw::default();
        for line in lines {
            raw.absorb(line);
        }
        raw
    }

    #[test]
    fn parses_ffprobe_output() {
        // 分数帧率 + avg 优先 + duration 截到整秒。
        let meta = raw_from(&[
            "width=1920",
            "height=1080",
            "avg_frame_rate=24000/1001",
            "r_frame_rate=24",
            "duration=12.5",
            "size=1048576",
        ])
        .finish()
        .expect("字段齐全应解析成功");

        assert_eq!(meta.resolution, Resolution::Fhd);
        assert!((meta.fps.as_f64() - 23.976).abs() < 0.01);
        assert_eq!(meta.duration, Duration::from_secs_f64(12.5));

        // avg 为 0/0 时退回 r_frame_rate。
        let meta = raw_from(&[
            "width=1280",
            "height=720",
            "avg_frame_rate=0/0",
            "r_frame_rate=60",
            "size=1",
        ])
        .finish()
        .expect("应退回 r_frame_rate");
        assert_eq!(meta.fps.as_f64(), 60.0);

        // 缺字段要报错，不能给出 0 分辨率的元数据。
        assert!(raw_from(&["width=1280", "height=720"]).finish().is_err());

        // 亚秒素材必须保留精度：截断到 0 会让采样阶段拿到 -t 0。
        let meta = raw_from(&[
            "width=640",
            "height=360",
            "avg_frame_rate=30",
            "duration=0.5",
            "size=1",
        ])
        .finish()
        .expect("应解析成功");
        assert_eq!(meta.duration, Duration::from_millis(500));
    }

    #[test]
    fn rotation_swaps_display_resolution_and_inverts_sar() {
        let meta = raw_from(&[
            "width=3840",
            "height=2160",
            "sample_aspect_ratio=8:9",
            "rotation=90",
            "avg_frame_rate=30",
            "size=1",
        ])
        .finish()
        .expect("字段齐全应解析成功");

        assert_eq!(meta.resolution, Resolution::Vuhd);
        assert_eq!(meta.sample_aspect_ratio(), Some((9, 8)));

        // -90 与 270 等价；180 不交换宽高。
        let meta = raw_from(&[
            "width=3840",
            "height=2160",
            "rotation=-90",
            "avg_frame_rate=30",
            "size=1",
        ])
        .finish()
        .expect("-90 应解析成功");
        assert_eq!(meta.resolution, Resolution::Vuhd);

        let meta = raw_from(&[
            "width=3840",
            "height=2160",
            "rotation=180",
            "avg_frame_rate=30",
            "size=1",
        ])
        .finish()
        .expect("180 应解析成功");
        assert_eq!(meta.resolution, Resolution::Uhd);
        assert_eq!(meta.sample_aspect_ratio(), None);
    }

    #[test]
    fn parses_sar_and_ignores_square_pixels() {
        assert_eq!(parse_sar("8:9"), Some((8, 9)));
        assert_eq!(parse_sar("1:1"), None);
        assert_eq!(parse_sar("0:9"), None);
        assert_eq!(parse_sar("N/A"), None);
    }

    #[test]
    fn legacy_rotate_tag_is_a_fallback_for_the_display_matrix() {
        // 旧式容器只给 TAG:rotate 时也要能换算出显示朝向。
        let meta = raw_from(&[
            "width=1920",
            "height=1080",
            "TAG:rotate=270",
            "avg_frame_rate=30",
            "size=1",
        ])
        .finish()
        .expect("标签形式也应解析成功");
        assert_eq!(meta.resolution, Resolution::Vfhd);

        // 显示矩阵优先于标签：两者同时存在时以矩阵为准。
        let meta = raw_from(&[
            "width=1920",
            "height=1080",
            "rotation=90",
            "TAG:rotate=270",
            "avg_frame_rate=30",
            "size=1",
        ])
        .finish()
        .expect("矩阵优先");
        assert_eq!(meta.resolution, Resolution::Vfhd);
    }

    /// 缺字段与帧率不可用是写在 `# Errors` 里的对外契约：错误要点名具体字段。
    #[test]
    fn missing_fields_and_unusable_rates_name_the_culprit() {
        let error = raw_from(&["height=1080", "avg_frame_rate=30", "size=1"])
            .finish()
            .expect_err("缺 width 应失败");
        assert!(
            format!("{error:#}").contains("缺少字段 width"),
            "错误应点名缺失字段：{error:#}"
        );

        let error = raw_from(&[
            "width=1920",
            "height=1080",
            "avg_frame_rate=0/0",
            "r_frame_rate=0/0",
            "size=1",
        ])
        .finish()
        .expect_err("两个帧率来源都不可用时应失败");
        let message = format!("{error:#}");
        assert!(message.contains("读取帧率失败"), "{message}");
        assert!(
            message.contains("avg_frame_rate") && message.contains("r_frame_rate"),
            "错误应同时说明两个来源：{message}"
        );
    }
}
