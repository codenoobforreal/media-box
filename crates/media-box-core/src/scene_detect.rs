//! 用 ffmpeg scdet 检测场景切点并解析日志。

use crate::ffmpeg_args::FfmpegCommand;
use crate::interrupter::Canceller;
use crate::process;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

/// 一条场景切点记录：切点分数与切点时间（秒）。
#[derive(Debug, PartialEq, PartialOrd, Clone, Copy)]
pub struct SceneCutDetectionRecord {
    scene_change_score: f64,
    scene_change_time_seconds: f64,
}

impl SceneCutDetectionRecord {
    /// 构造切点记录。
    pub fn new(scene_change_score: f64, scene_change_time_seconds: f64) -> Self {
        Self {
            scene_change_score,
            scene_change_time_seconds,
        }
    }

    /// 切点分数。
    pub fn scene_change_score(self) -> f64 {
        self.scene_change_score
    }

    /// 切点时间（秒）。
    pub fn scene_change_time_seconds(self) -> f64 {
        self.scene_change_time_seconds
    }
}

/// 对单个视频执行场景切点检测。
#[derive(Debug, PartialEq, Clone, Eq, PartialOrd, Ord)]
pub struct SceneCutDetector {
    input_video_path: PathBuf,
}

impl SceneCutDetector {
    /// 对指定视频构造检测器。
    pub fn new(input_video_path: &Path) -> Self {
        Self {
            input_video_path: input_video_path.to_path_buf(),
        }
    }

    /// 运行 ffmpeg scdet 并返回按时间升序的切点记录。
    ///
    /// # Errors
    ///
    /// 子进程启动或读取失败、ffmpeg 非零退出，或期间检测到取消时返回错误。
    pub fn detect_scene_cuts(&self, canceller: &Canceller) -> Result<Vec<SceneCutDetectionRecord>> {
        let mut records = Vec::new();

        let output = process::run(self.command(), canceller, |_, line| {
            if let Some(record) = parse_scdet_log_line(line) {
                records.push(record);
            }
        })?;

        if !output.success() {
            return Err(anyhow::Error::new(output.failure())).context("场景检测失败");
        }

        Ok(records)
    }

    fn command(&self) -> Command {
        FfmpegCommand::new()
            .no_stats()
            .no_audio_subtitle_data()
            .input(&self.input_video_path)
            .video_filter("scdet")
            .null_output()
            .build()
    }
}

/// 解析形如 `[scdet @ ...] lavfi.scd.score: 12.3, lavfi.scd.time: 4.5` 的日志行。
pub fn parse_scdet_log_line(log_line: &str) -> Option<SceneCutDetectionRecord> {
    Some(SceneCutDetectionRecord::new(
        number_after(log_line, "lavfi.scd.score: ")?,
        number_after(log_line, "lavfi.scd.time: ")?,
    ))
}

fn number_after(log_line: &str, marker: &str) -> Option<f64> {
    let start = log_line.find(marker)? + marker.len();
    // scdet 的 score 可以为负，所以数字串允许前导/内嵌的 '-'。
    let end = log_line[start..]
        .find(|character: char| !character.is_ascii_digit() && character != '.' && character != '-')
        .map_or(log_line.len(), |offset| start + offset);

    log_line[start..end].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_keeps_scdet_argument_order() {
        let detector = SceneCutDetector::new(Path::new("in.mkv"));
        let command = detector.command();
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "-hide_banner",
                "-nostats",
                "-an",
                "-sn",
                "-dn",
                "-i",
                "in.mkv",
                "-vf",
                "scdet",
                "-f",
                "null",
                "-",
            ]
        );
    }

    #[test]
    fn parses_scdet_line() {
        let record =
            parse_scdet_log_line("[scdet @ 000001] lavfi.scd.score: 12.3, lavfi.scd.time: 4.56")
                .unwrap();
        assert!((record.scene_change_score() - 12.3).abs() < 1e-9);
        assert!((record.scene_change_time_seconds() - 4.56).abs() < 1e-9);
        assert!(parse_scdet_log_line("frame= 10").is_none());
    }

    #[test]
    fn parses_negative_scdet_scores() {
        // scdet 的分数可以为负，不能被解析器当成非法输入丢弃。
        let record =
            parse_scdet_log_line("[scdet @ 000001] lavfi.scd.score: -1.25, lavfi.scd.time: 7.5")
                .unwrap();
        assert!((record.scene_change_score() + 1.25).abs() < 1e-9);
        assert!((record.scene_change_time_seconds() - 7.5).abs() < 1e-9);
    }

    /// 垃圾行只丢弃、不 panic：解析器直接吃 ffmpeg 的原始输出。
    #[test]
    fn malformed_lines_are_dropped_without_panicking() {
        let long_line = "x".repeat(100_000);

        for line in [
            "",
            "frame= 10",
            "[scdet @ 000001] lavfi.scd.score: 12.3",
            "[scdet @ 000001] lavfi.scd.score: abc, lavfi.scd.time: 4.5",
            "[scdet @ 000001] lavfi.scd.time: 4.5",
            long_line.as_str(),
        ] {
            assert!(
                parse_scdet_log_line(line).is_none(),
                "应丢弃：{}",
                &line[..line.len().min(40)]
            );
        }
    }
}
