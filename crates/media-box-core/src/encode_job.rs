//! 正式编码：组装 ffmpeg 命令、解析进度并执行。

use crate::encoder::Av1EncodeArgs;
use crate::ffmpeg_args::FfmpegCommand;
use crate::interrupter::Canceller;
use crate::output_spec::OutputSpec;
use crate::process::{self, Stream};
use crate::progress::{
    FfmpegProgressLineParser, MIN_DELTA_PERCENT, ProgressEmitter, ProgressSnapshot,
};
use crate::report::Reporter;
use anyhow::{Context, Result};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

/// 进度行的最短发布间隔：ffmpeg 约每 0.5s 产一条进度样本，按 1s 节流在
/// 刷新频率与响应性之间取衡；与 `MIN_DELTA_PERCENT` 形成双重限流。
const PROGRESS_PUBLISH_INTERVAL: Duration = Duration::from_secs(1);

/// 组装正式编码的 ffmpeg 命令（含 -progress pipe:1 与降码滤镜）。
pub fn build_command(
    input: &Path,
    output: &Path,
    args: Av1EncodeArgs,
    spec: OutputSpec,
) -> Command {
    let mut builder = FfmpegCommand::new()
        .quiet()
        .raw(&["-progress", "pipe:1"])
        .no_data_subtitle()
        .input(input);

    args.apply(builder.as_command_mut());
    let builder = builder.raw(&["-c:a", "copy"]);

    let builder = match spec.video_filter() {
        Some(filter) => builder.video_filter(&filter),
        None => builder,
    };

    builder.output(output).build()
}

/// 执行编码并解析进度；失败或取消时删除半成品输出，成功返回输出字节数。
///
/// 优先用 `total_size` 进度行；ffmpeg 未上报时回退到输出文件的 metadata，
/// 避免成功编码却因缺少进度字段而丢失成功报告。
///
/// # Errors
///
/// 编码进程失败、读取输出体积失败或期间检测到取消时返回错误（半成品会被清理）。
pub fn run(
    command: Command,
    output_path: &Path,
    canceller: &Canceller,
    reporter: &Reporter,
    total_duration: Duration,
) -> Result<u64> {
    // 编码起点：进度行的「已用」与 ETA 的速度基准都只统计编码本身，
    // 不含同一文件前面的元数据 / 场景采样 / 颗粒分析 / CRF 搜索阶段。
    let encode_started = Instant::now();
    let mut parser = FfmpegProgressLineParser::default();
    let mut emitter = ProgressEmitter::new(None, total_duration, MIN_DELTA_PERCENT);
    let mut last_published_at = Instant::now();

    let result = process::run(command, canceller, |stream, line| {
        if stream != Stream::Stdout {
            return;
        }

        let Some(sample) = parser.push_line(line) else {
            return;
        };

        if last_published_at.elapsed() < PROGRESS_PUBLISH_INTERVAL {
            return;
        }

        if let Some(progress) = emitter.update(sample, encode_started.elapsed()) {
            reporter.progress(progress);
            last_published_at = Instant::now();
        }
    });

    match result {
        Ok(output) if output.success() => {
            // 先取体积再上报 100%：兜底读 metadata 失败时不应先显示"完成"再报错。
            let bytes = match parser.total_size_bytes() {
                Some(bytes) => bytes,
                None => fs::metadata(output_path)
                    .with_context(|| format!("读取输出文件体积 {}", output_path.display()))?
                    .len(),
            };
            reporter.progress(ProgressSnapshot::new(
                100.0,
                encode_started.elapsed(),
                Some(Duration::ZERO),
            ));
            Ok(bytes)
        }
        Ok(output) => {
            let _ = fs::remove_file(output_path);
            Err(anyhow::Error::new(output.failure())).context("压缩失败")
        }
        Err(error) => {
            let _ = fs::remove_file(output_path);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::byte_size::ByteSize;
    use crate::output_spec::OutputSpec;
    use crate::probe::SourceMeta;
    use crate::resolution::Resolution;
    use crate::value::{ConstantRateFactor, EncoderPreset, FilmGrain, FrameRatePerSecond};

    #[test]
    fn command_keeps_progress_and_filter_order() {
        let meta = SourceMeta::new(
            Resolution::Uhd,
            None,
            FrameRatePerSecond::new(60.0).expect("测试帧率必须合法"),
            Duration::ZERO,
            ByteSize::b(0),
        );
        let spec = OutputSpec::resolve(
            meta,
            Some(Resolution::Fhd),
            Some(FrameRatePerSecond::new(30.0).expect("测试帧率必须合法")),
        );
        let args = Av1EncodeArgs::new(
            EncoderPreset::new(6).unwrap(),
            ConstantRateFactor::new(28.0).unwrap(),
            FilmGrain::new(5).unwrap(),
        );
        let command = build_command(Path::new("in.mkv"), Path::new("out.mp4"), args, spec);
        let got: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        // 输出路径必须以 OsStr 原样落在最后一个参数上，不能退化成字符串。
        assert_eq!(
            command.get_args().last(),
            Some(std::ffi::OsStr::new("out.mp4"))
        );
        assert_eq!(
            got,
            [
                "-hide_banner",
                "-v",
                "error",
                "-progress",
                "pipe:1",
                "-dn",
                "-sn",
                "-i",
                "in.mkv",
                "-c:v",
                "libsvtav1",
                "-preset",
                "6",
                "-crf",
                "28",
                "-flags",
                "-cgop",
                "-pix_fmt",
                "yuv420p10le",
                "-svtav1-params",
                "tune=5:keyint=-1:qp-scale-compress-strength=1:film-grain=5",
                "-c:a",
                "copy",
                "-vf",
                "fps=30,scale=1920:1080:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=lanczos",
                "-y",
                "out.mp4",
            ]
        );
    }
}
