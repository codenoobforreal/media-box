//! 压缩流水线编排：扫描输入、按阶段处理每个视频、处理取消。

use crate::byte_size::ByteSize;
use crate::crf_probe::{Journal, ProbeContext, ProbeContextParams, SampleProbe, SpecLabel};
use crate::crf_search::{CrfSearchOutcome, CrfSearcher, SampleMeasurer};
use crate::encode_job;
use crate::encoder::{
    Av1EncodeArgs, BitrateReduceSettings, FrameRateReduce, GopMode, ResolutionDownScaling,
};
use crate::film_grain::FilmGrainCalculator;
use crate::format::format_compact_decimal;
use crate::interrupter::{Cancelled, Canceller};
use crate::media_scan::collect_videos;
use crate::output_path;
use crate::probe;
use crate::process;
use crate::report::{JobParams, Reporter, Stage, SuccessReport};
use crate::resolution::Resolution;
use crate::scene_detect::SceneCutDetector;
use crate::scene_sampler::{SceneSample, SceneSampler};
use crate::ui::{Ui, UiOptions};
use crate::value::{EncoderPreset, FrameRatePerSecond, VmafScore};
use anyhow::{Result, bail};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// 一次压缩任务的配置。与 CLI 解耦：库不依赖 clap，由应用层把解析结果映射进来。
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub struct CompressOptions {
    /// 输入文件或目录；目录按 `depth` 递归。
    pub inputs: Vec<PathBuf>,
    /// 输出分辨率上限，`None` 表示不缩放。
    pub resolution: Option<Resolution>,
    /// 输出目录，`None` 表示与源文件同目录。
    pub output_dir: Option<PathBuf>,
    /// 目录递归深度。
    pub depth: u8,
    /// 帧率上限，`None` 表示不降帧。
    pub fps: Option<FrameRatePerSecond>,
    /// SVT-AV1 preset。
    pub preset: EncoderPreset,
    /// 目标 VMAF 分数。
    pub vmaf_score: VmafScore,
    /// 关键帧策略（GOP 模式）。
    pub gop: GopMode,
    /// 汇总页是否始终输出逐参数形式的命令。
    pub ui_verbose: bool,
    /// 完整 ffmpeg 命令的归档路径。
    pub commands_file: Option<PathBuf>,
}

impl CompressOptions {
    /// 构造压缩配置；各参数与 CLI 选项一一对应（映射关系见二进制 crate 的 `cli` 模块）。
    #[expect(
        clippy::too_many_arguments,
        clippy::fn_params_excessive_bools,
        reason = "与 CLI 参数一一对应的配置构造器"
    )]
    pub fn new(
        inputs: Vec<PathBuf>,
        resolution: Option<Resolution>,
        output_dir: Option<PathBuf>,
        depth: u8,
        fps: Option<FrameRatePerSecond>,
        preset: EncoderPreset,
        vmaf_score: VmafScore,
        gop: GopMode,
        ui_verbose: bool,
        commands_file: Option<PathBuf>,
    ) -> Self {
        Self {
            inputs,
            resolution,
            output_dir,
            depth,
            fps,
            preset,
            vmaf_score,
            gop,
            ui_verbose,
            commands_file,
        }
    }
}

/// 压缩流水线入口：持有配置，逐个文件走完整阶段。
#[derive(Debug)]
pub struct Compressor {
    options: CompressOptions,
}

impl Compressor {
    /// 用配置构造压缩器。
    pub fn new(options: CompressOptions) -> Self {
        Self { options }
    }

    /// 按顺序压缩队列中的全部视频。
    ///
    /// 单个文件失败只报告并继续下一个；用户取消时立即停止。
    ///
    /// # Errors
    ///
    /// 输入路径下没有任何视频文件时返回错误。
    pub fn run(&self, canceller: &Canceller) -> Result<()> {
        let queue = collect_videos(&self.options.inputs, Some(self.options.depth))?;

        if queue.is_empty() {
            bail!("在输入路径中未找到视频文件：\n{:?}", self.options.inputs);
        }

        let ui = Ui::install(
            &queue,
            UiOptions {
                verbose: self.options.ui_verbose,
                commands_file: self.options.commands_file.clone(),
            },
        );
        let reporter = ui.reporter();

        // 按扫描顺序（已按路径排序）处理，保证同一输入的处理顺序稳定。
        for video_path in queue {
            if canceller.is_cancelled() {
                reporter.cancelled();
                break;
            }

            reporter.job_started(&video_path);
            reporter.params(self.initial_params());

            let mut runtime = JobRuntime::default();
            match self.compress_one(&video_path, canceller, reporter, &mut runtime) {
                Ok(report) => reporter.job_completed(video_path, report),
                Err(error) if Cancelled::is_in(&error) => {
                    reporter.cancelled();
                    break;
                }
                Err(error) => reporter.job_failed(video_path, format!("{error:#}"), runtime.stage),
            }
        }

        ui.shutdown()
    }

    /// 文件开始时就已知的参数：preset、目标 VMAF、分辨率与帧率上限。
    fn initial_params(&self) -> JobParams {
        JobParams {
            preset: Some(self.options.preset),
            vmaf: Some(self.options.vmaf_score),
            gop: Some(self.options.gop),
            resolution: self.options.resolution.map(|value| value.to_string()),
            fps: self
                .options
                .fps
                .map(|value| format!("{} fps 上限", format_compact_decimal(value.as_f64()))),
            ..JobParams::default()
        }
    }

    fn compress_one(
        &self,
        video_path: &Path,
        canceller: &Canceller,
        reporter: &Reporter,
        runtime: &mut JobRuntime,
    ) -> Result<Option<SuccessReport>> {
        let started_at = Instant::now();

        runtime.stage = Stage::Metadata;
        reporter.stage(Stage::Metadata, started_at.elapsed());
        let metadata = probe::read_metadata(video_path, canceller)?;

        let settings = BitrateReduceSettings::new(
            ResolutionDownScaling::new(self.options.resolution, metadata.resolution()),
            FrameRateReduce::new(self.options.fps, metadata.fps()),
        );

        let mut params = self.initial_params();
        params.resolution = Some(format!(
            "{} → {}",
            metadata.resolution(),
            settings.output_resolution()
        ));
        // 分数帧率（24000/1001）直接打印会带一长串循环小数，统一走 format_compact_decimal。
        let source_fps = metadata.fps().as_f64();
        let target_fps = settings.target_fps().as_f64();
        params.fps = Some(fps_display(source_fps, target_fps));
        reporter.params(params.clone());

        let samples = Self::scene_samples(
            video_path,
            metadata.duration(),
            canceller,
            reporter,
            started_at.elapsed(),
        )?;

        runtime.stage = Stage::FilmGrain;
        reporter.stage(Stage::FilmGrain, started_at.elapsed());
        let film_grain =
            FilmGrainCalculator::new(video_path, &samples, reporter).calculate(canceller)?;
        params.film_grain = Some(film_grain);
        reporter.params(params.clone());

        let output_base =
            output_path::output_base_path(video_path, self.options.output_dir.as_deref())?;

        runtime.stage = Stage::CrfSearch;
        reporter.stage(Stage::CrfSearch, started_at.elapsed());
        let mut probe = SampleProbe::new(ProbeContext::new(ProbeContextParams {
            input: video_path,
            settings,
            preset: self.options.preset,
            gop: self.options.gop,
            film_grain,
            samples: &samples,
            canceller,
            reporter,
            started_at,
        }));
        // 单口径（未降规格）下轮次行不标「同规格」；journal 与搜索需要同一判定。
        let spec_label = if probe.full_spec_is_distinct() {
            SpecLabel::Dual
        } else {
            SpecLabel::Single
        };
        let mut journal = Journal::new(reporter, started_at, spec_label);
        // 变形 SAR 素材按显示面积分档：coded 1440x1080 + SAR 4:3 的显示面积是 1080p，
        // 不能按 coded 像素落到更低的 CRF 区间。
        let output = settings.output_resolution();
        let output_pixels = metadata.sample_aspect_ratio().map_or_else(
            || output.pixels(),
            |(num, den)| {
                let scaled =
                    u64::from(output.width()) * u64::from(output.height()) * u64::from(num);
                // 四舍五入而非整除截断：截断可能把面积切到下一档档位。
                let rounded = (scaled + u64::from(den) / 2) / u64::from(den);
                u32::try_from(rounded).unwrap_or(u32::MAX)
            },
        );
        let outcome = CrfSearcher::new_by_pixels(self.options.vmaf_score, output_pixels)
            .search(&mut probe, &mut journal)?;

        // 全规格只做告警：它衡量的是「上采样回源分辨率后的总损失」，降规格时
        // 这部分是用户主动选择的分辨率削减，不是编码质量问题，不能拿它否定 CRF。
        self.report_full_spec(&mut probe, &outcome, reporter)?;

        params.crf = Some(outcome.crf);
        params.crf_basis = Some(outcome.basis);
        reporter.params(params.clone());

        let final_path =
            output_path::final_output_path(&output_base, output_path::now_unix_seconds())?;
        params.output = Some(final_path.clone());
        reporter.params(params);

        runtime.stage = Stage::Encode;
        // CRF 已在右侧编码参数栏展示，阶段行只保留耗时，避免同一数字出现两处。
        reporter.stage(Stage::Encode, started_at.elapsed());

        let encode_args = Av1EncodeArgs::new(self.options.preset, outcome.crf, film_grain)
            .with_gop(self.options.gop, settings.target_fps().as_f64());
        let command = encode_job::build_command(video_path, &final_path, encode_args, settings);
        let command_string = process::display_command(&command);

        let output_size = encode_job::run(
            command,
            &final_path,
            canceller,
            reporter,
            metadata.duration(),
        )?;

        Ok(Some(SuccessReport::new(
            video_path.to_path_buf(),
            final_path,
            metadata.size(),
            ByteSize::b(output_size),
            metadata.duration(),
            started_at.elapsed(),
            command_string,
        )))
    }

    /// 搜索完成后测一次全规格分数，只在低于目标时告警。
    ///
    /// 全规格衡量的是「上采样回源分辨率后的总损失」。降规格时这部分差距来自
    /// 用户主动选择的分辨率削减，不是编码质量问题，因此不改变已选定的 CRF。
    /// 未降规格时两口径等价，不必再测一次。
    fn report_full_spec(
        &self,
        probe: &mut SampleProbe<'_>,
        outcome: &CrfSearchOutcome,
        reporter: &Reporter,
    ) -> Result<()> {
        if !probe.full_spec_is_distinct() {
            return Ok(());
        }

        match probe.measure_full_spec_once(outcome.crf) {
            Ok(Some(full_score)) => {
                if let Some(message) =
                    full_spec_warning(full_score, self.options.vmaf_score.as_f64(), &outcome.basis)
                {
                    reporter.warning(message);
                }
            }
            Ok(None) => {}
            // 取消必须原样上抛：吞掉会让它一路拖到正式编码才被发现。
            Err(error) if Cancelled::is_in(&error) => return Err(error),
            Err(error) => reporter.warning(format!("全规格测量失败：{error:#}")),
        }

        Ok(())
    }

    fn scene_samples(
        video_path: &Path,
        duration: Duration,
        canceller: &Canceller,
        reporter: &Reporter,
        elapsed: Duration,
    ) -> Result<Vec<SceneSample>> {
        reporter.stage(Stage::SceneSampling, elapsed);
        let sampler = SceneSampler::default();
        sampler.validate()?;

        if !sampler.needs_scene_detection(duration) {
            return Ok(sampler.fallback_samples(duration));
        }

        let cuts = match SceneCutDetector::new(video_path).detect_scene_cuts(canceller) {
            Ok(cuts) => cuts,
            Err(error) if Cancelled::is_in(&error) => return Err(error),
            Err(_) => return Ok(sampler.fallback_samples(duration)),
        };

        Ok(sampler.plan_samples(&cuts, duration))
    }
}

/// 帧率参数行的文案：未降帧显示「跟随源」，降帧显示「源 → 目标」。
///
/// 未降帧时目标帧率就是源帧率（原样返回或用户上限不生效），逐位相等是构造性保证。
#[expect(
    clippy::float_cmp,
    reason = "target_fps 要么原样返回源帧率、要么返回用户上限，逐位相等是构造性保证"
)]
fn fps_display(source_fps: f64, target_fps: f64) -> String {
    if target_fps == source_fps {
        format!("跟随源（{}）", format_compact_decimal(source_fps))
    } else {
        format!(
            "{} → {}",
            format_compact_decimal(source_fps),
            format_compact_decimal(target_fps)
        )
    }
}

/// 全规格低于目标时的告警文案；达标时返回 `None`。
///
/// 文案必须说明同规格是否达标：下界保底时同规格本身就没达标，
/// 不能一律写「同规格已达标」。
fn full_spec_warning(full_score: f64, target: f64, same_spec_basis: &str) -> Option<String> {
    if full_score >= target {
        return None;
    }

    let same_spec_note = if same_spec_basis.contains("下界保底") {
        "同规格亦未达标"
    } else {
        "同规格已达标"
    };
    Some(format!(
        "全规格 VMAF {full_score:.2} < 目标 {target}，来自降规格损失（{same_spec_note}），不代表编码异常"
    ))
}

/// 单文件运行期状态：记录失败时的阶段，供汇总页展示上下文。
#[derive(Debug, Default)]
struct JobRuntime {
    stage: Stage,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fps_line_says_follow_source_when_not_reduced() {
        assert_eq!(fps_display(23.976, 23.976), "跟随源（23.976）");
        assert_eq!(fps_display(60.0, 60.0), "跟随源（60）");
    }

    #[test]
    fn fps_line_shows_source_and_target_when_reduced() {
        assert_eq!(fps_display(60.0, 30.0), "60 → 30");
        assert_eq!(fps_display(23.976, 24.0), "23.976 → 24");
    }

    #[test]
    fn full_spec_warning_explains_the_downscale_loss() {
        let warning =
            full_spec_warning(80.0, 88.0, "同规格 89.20 ≥ 目标 88").expect("低于目标应有告警");
        assert!(warning.contains("来自降规格损失"), "{warning}");
        assert!(warning.contains("同规格已达标"), "{warning}");
        assert!(warning.contains("80.00"), "应带全规格分数：{warning}");

        // 下界保底时同规格本身没达标，文案不能反着写。
        let warning = full_spec_warning(80.0, 88.0, "下界保底：同规格 80.00 < 目标 88")
            .expect("低于目标应有告警");
        assert!(warning.contains("同规格亦未达标"), "{warning}");
    }

    #[test]
    fn full_spec_at_or_above_target_does_not_warn() {
        assert_eq!(
            full_spec_warning(88.0, 88.0, "同规格 88.50 ≥ 目标 88"),
            None
        );
        assert_eq!(
            full_spec_warning(92.0, 88.0, "同规格 92.00 ≥ 目标 88"),
            None
        );
    }
}
