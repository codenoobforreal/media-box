//! CRF 搜索的测量实现：用 ffmpeg + libvmaf 在场景样本上测分，并适配搜索日志。

use crate::crf_search::{RoundKind, RoundRecord, SampleMeasurer, SearchJournal};
use crate::encoder::{Av1EncodeArgs, BitrateReduceSettings, GopMode};
use crate::ffmpeg_args::FfmpegCommand;
use crate::format::format_compact_decimal;
use crate::interrupter::{Cancelled, Canceller};
use crate::process;
use crate::report::{Reporter, Stage};
use crate::scene_sampler::SceneSample;
use crate::stats::f64_median;
use crate::temp_files;
use crate::value::{ConstantRateFactor, EncoderPreset, FilmGrain};
use crate::vmaf::{self, VmafMeasureMode};
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

/// 构造 `ProbeContext` 的入参集合，避免构造函数参数过多。
#[derive(Debug)]
pub struct ProbeContextParams<'a> {
    /// 源视频路径（样本源标识也由此派生）。
    pub input: &'a Path,
    /// 分辨率 / 帧率缩减设置。
    pub settings: BitrateReduceSettings,
    /// SVT-AV1 preset。
    pub preset: EncoderPreset,
    /// 关键帧策略；样本编码必须与正式编码同口径，否则 CRF 测量失真。
    pub gop: GopMode,
    /// 已测得的颗粒强度。
    pub film_grain: FilmGrain,
    /// 场景样本列表。
    pub samples: &'a [SceneSample],
    /// 取消状态。
    pub canceller: &'a Canceller,
    /// 事件上报方。
    pub reporter: &'a Reporter,
    /// 本文件处理起始时刻，用于阶段耗时。
    pub started_at: Instant,
}

/// 一次 CRF 搜索所需的全部输入与状态。
#[derive(Debug)]
pub struct ProbeContext<'a> {
    input: &'a Path,
    settings: BitrateReduceSettings,
    preset: EncoderPreset,
    gop: GopMode,
    film_grain: FilmGrain,
    samples: &'a [SceneSample],
    canceller: &'a Canceller,
    reporter: &'a Reporter,
    started_at: Instant,
}

impl<'a> ProbeContext<'a> {
    /// 由入参集合构造上下文。
    #[expect(
        clippy::needless_pass_by_value,
        reason = "入参集合刻意按值接收，调用点一次性交出全部字段，无需生命周期标注"
    )]
    pub fn new(params: ProbeContextParams<'a>) -> Self {
        let ProbeContextParams {
            input,
            settings,
            preset,
            gop,
            film_grain,
            samples,
            canceller,
            reporter,
            started_at,
        } = params;

        Self {
            input,
            settings,
            preset,
            gop,
            film_grain,
            samples,
            canceller,
            reporter,
            started_at,
        }
    }
}

/// 组装 VMAF 测量命令：第一路是已编码样本，第二路是源片同一时间点。
///
/// 两路都不加 `-export_side_data +film_grain`：测量目标是颗粒合成后的最终观感，
/// 让两路按各自码流正常合成颗粒，口径一致。该选项只作用于紧随其后的那一路输入，
/// 单侧设置会让参考帧与失真帧的颗粒状态不一致。
///
/// 纯组装、不启动进程，便于用 `get_args()` 做静态断言。
fn build_vmaf_command(
    input: &Path,
    distorted: &Path,
    sample: &SceneSample,
    filter: &str,
) -> Command {
    FfmpegCommand::new()
        .no_stats()
        .no_audio_subtitle_data()
        .input(distorted)
        .seek(sample.start())
        .input(input)
        .duration(sample.duration())
        .lavfi(filter)
        .null_output()
        .build()
}

/// 组装样本编码命令：从源片截取一段样本区间，按给定 CRF 编成 AV1。
///
/// `-fps_mode passthrough` 保留源的帧时序：VFR 源默认被 ffmpeg 重采样成 CFR，
/// 那样样本的帧与原始参考路不再一一对应，VMAF 会成片错帧。
///
/// 纯组装、不启动进程，便于用 `get_args()` 做静态断言。
fn build_sample_command(
    input: &Path,
    output_path: &Path,
    sample: &SceneSample,
    args: Av1EncodeArgs,
    filter: Option<&str>,
) -> Command {
    let mut builder = FfmpegCommand::new()
        .quiet()
        .no_audio_subtitle_data()
        .seek(sample.start())
        .input(input)
        .duration(sample.duration());

    args.apply(builder.as_command_mut());

    if let Some(filter) = filter {
        builder = builder.video_filter(filter);
    }

    builder
        .raw(&["-fps_mode", "passthrough"])
        .output(output_path)
        .build()
}

/// 搜索期编码样本缓存。
///
/// 同一 `(crf, 样本序号)` 的编码产物与测量口径无关：同规格和全规格只是
/// VMAF 滤镜图不同，编码命令完全一致。缓存让第二次口径跳过编码。
#[derive(Debug, Default)]
struct SampleCache {
    paths: HashMap<(ConstantRateFactor, usize), PathBuf>,
}

impl SampleCache {
    /// 查缓存；命中返回 true，调用方应直接复用 `path()` 指向的文件。
    fn contains(&self, crf: ConstantRateFactor, index: usize) -> bool {
        self.paths.contains_key(&(crf, index))
    }

    /// 记住一个已成功编码的样本路径。
    fn insert(&mut self, crf: ConstantRateFactor, index: usize, path: PathBuf) {
        self.paths.insert((crf, index), path);
    }

    /// 已缓存样本的路径。
    fn path(&self, crf: ConstantRateFactor, index: usize) -> &Path {
        &self.paths[&(crf, index)]
    }
}

impl Drop for SampleCache {
    fn drop(&mut self) {
        for path in self.paths.values() {
            let _ = fs::remove_file(path);
        }
        // 正常退出后不留空目录；非空（其它 probe 仍在用）时 remove_dir 静默失败。
        let _ = fs::remove_dir(temp_files::dir());
    }
}

/// 采样测分器：把每个场景样本编码后用 libvmaf 测分，实现 `SampleMeasurer`。
#[derive(Debug)]
pub struct SampleProbe<'a> {
    context: ProbeContext<'a>,
    filters: [String; 2],
    sample_filter: Option<String>,
    /// 搜索期缓存；随 probe 一起 drop 时批量清理。
    cache: SampleCache,
}

impl<'a> SampleProbe<'a> {
    /// 由上下文构造测分器，预生成同规格 / 全规格两套滤镜图。
    pub fn new(context: ProbeContext<'a>) -> Self {
        let settings = context.settings;
        let sample_filter = settings.video_filter();
        let spec = vmaf::VideoSpec {
            source_resolution: settings.input_resolution(),
            output_resolution: settings.output_resolution(),
            filter: sample_filter.as_deref(),
        };

        Self {
            filters: [
                vmaf::filter_graph(VmafMeasureMode::SameSpec, spec),
                vmaf::filter_graph(VmafMeasureMode::FullSpec, spec),
            ],
            sample_filter,
            cache: SampleCache::default(),
            context,
        }
    }

    fn filter(&self, mode: VmafMeasureMode) -> &str {
        match mode {
            VmafMeasureMode::SameSpec => &self.filters[0],
            VmafMeasureMode::FullSpec => &self.filters[1],
        }
    }

    /// 搜索完成后单独测一次全规格分数，只用于告警，不参与 CRF 判定。
    ///
    /// 样本编码产物与同规格口径共用缓存；总体失败才报错，部分样本失败仍取中位数。
    ///
    /// # Errors
    ///
    /// 用户取消，或全部样本均未产生分数时返回错误。
    pub fn measure_full_spec_once(&mut self, crf: ConstantRateFactor) -> Result<Option<f64>> {
        self.median_vmaf(crf, VmafMeasureMode::FullSpec)
    }

    fn temp_output_path(&self, crf: ConstantRateFactor, index: usize) -> PathBuf {
        // 源标识取自输入路径的哈希：既不含 stem 的长度预算，也避免并发互踩；
        // 容器固定 mp4，与源文件扩展名无关。
        temp_files::sample_path(self.context.input, crf.as_f64(), index)
    }

    /// 所有样本 VMAF 的中位数；单样本失败只跳过，不中断整轮搜索。
    fn median_vmaf(
        &mut self,
        crf: ConstantRateFactor,
        mode: VmafMeasureMode,
    ) -> Result<Option<f64>> {
        let total = self.context.samples.len();
        let mut scores = Vec::with_capacity(total);

        for (index, sample) in self.context.samples.iter().enumerate() {
            self.context.canceller.check()?;

            let position_seconds = sample.start().as_secs();

            if !self.cache.contains(crf, index) {
                let path = self.temp_output_path(crf, index);
                self.context.reporter.stage_detail(
                    Stage::CrfSearch,
                    format!(
                        "CRF {:.2} · 样本 {}/{total} · {} · 编码",
                        crf.as_f64(),
                        index + 1,
                        mode.label()
                    ),
                    self.context.started_at.elapsed(),
                );

                if let Err(error) = self.encode_sample(crf, sample, &path) {
                    if Cancelled::is_in(&error) {
                        return Err(error);
                    }

                    self.context.reporter.warning(format!(
                        "样本编码失败（{position_seconds}s），已跳过：{error:#}"
                    ));
                    continue;
                }

                // 只登记编码成功的样本：失败的半成品不能喂给下一口径。
                self.cache.insert(crf, index, path);
            }

            let distorted = self.cache.path(crf, index);

            self.context.reporter.stage_detail(
                Stage::CrfSearch,
                format!(
                    "CRF {:.2} · 样本 {}/{total} · {} · VMAF 测量",
                    crf.as_f64(),
                    index + 1,
                    mode.label()
                ),
                self.context.started_at.elapsed(),
            );

            match self.measure_vmaf(sample, distorted, mode) {
                Ok(Some(score)) => scores.push(score),
                Ok(None) => self
                    .context
                    .reporter
                    .warning(format!("样本 {position_seconds}s 未产生 VMAF 分数，已跳过")),
                Err(error) if Cancelled::is_in(&error) => return Err(error),
                Err(error) => self.context.reporter.warning(format!(
                    "样本 {position_seconds}s 的 VMAF 测量失败，已跳过：{error:#}"
                )),
            }
        }

        summarize_scores(&mut scores, total, crf, mode)
    }

    fn encode_sample(
        &self,
        crf: ConstantRateFactor,
        sample: &SceneSample,
        output_path: &Path,
    ) -> Result<()> {
        // ffmpeg 不会为输出创建父目录；进程专属目录可能不存在（首次使用，
        // 或上一次强退 cleanup 之后），必须在调用前建好。
        if let Some(parent) = output_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建临时样本目录 {}", parent.display()))?;
        }

        let command = build_sample_command(
            self.context.input,
            output_path,
            sample,
            Av1EncodeArgs::new(self.context.preset, crf, self.context.film_grain).with_gop(
                self.context.gop,
                self.context.settings.target_fps().as_f64(),
            ),
            self.sample_filter.as_deref(),
        );

        // 失败（含取消）时 ffmpeg 可能留下半成品：它不会注册进 cache，
        // 因此 SampleCache::drop 清理不到。这里就地删除。
        // 路径由 (crf, index) 唯一确定，不会碰到其它已缓存样本。
        let output = match process::run(command, self.context.canceller, |_, _| {}) {
            Ok(output) => output,
            Err(error) => {
                discard_failed_sample(output_path);
                return Err(error);
            }
        };

        if output.success() {
            Ok(())
        } else {
            discard_failed_sample(output_path);
            bail!("样本编码失败：{}", output.failure_message())
        }
    }

    fn measure_vmaf(
        &self,
        sample: &SceneSample,
        distorted: &Path,
        mode: VmafMeasureMode,
    ) -> Result<Option<f64>> {
        let command = build_vmaf_command(self.context.input, distorted, sample, self.filter(mode));

        let output = process::run(command, self.context.canceller, |_, _| {})?;

        if !output.success() {
            bail!("VMAF 测量失败：{}", output.failure_message());
        }

        Ok(vmaf::parse_score(output.stderr_lines()))
    }
}

/// 汇总样本分数：部分失败照常取中位数，全部失败则报错而非返回 `None`。
///
/// 全样本失败意味着测量链路整体不可用（如样本编码全部失败），此时必须让
/// 任务失败；若返回 `None`，CRF 搜索会把它当作「无法测得」并静默退回最优
/// 画质，掩盖真实故障。
fn summarize_scores(
    scores: &mut [f64],
    total: usize,
    crf: ConstantRateFactor,
    mode: VmafMeasureMode,
) -> Result<Option<f64>> {
    if total > 0 && scores.is_empty() {
        bail!(
            "CRF {:.2} 的{}测量失败：全部 {total} 个样本均未产生分数",
            crf.as_f64(),
            mode.label()
        );
    }
    Ok(f64_median(scores))
}

/// 删除一次失败的样本编码留下的半成品。
///
/// 路径由 `(crf, index)` 唯一确定，而只有编码成功的样本才会注册进
/// [`SampleCache`]，所以这里删除的必然是未缓存的产物，不会误伤其它样本。
fn discard_failed_sample(path: &Path) {
    let _ = fs::remove_file(path);
}

impl SampleMeasurer for SampleProbe<'_> {
    fn measure(&mut self, crf: ConstantRateFactor, mode: VmafMeasureMode) -> Result<Option<f64>> {
        // 部分样本失败已在 median_vmaf 内逐条 warning 并跳过；只有测量链路整体
        // 失效（全样本失败）才会返回 Err。这里必须上抛：吞成 Ok(None) 会让
        // CRF 搜索静默退回下界，把真实故障伪装成「最优画质」。
        match self.median_vmaf(crf, mode) {
            Ok(score) => Ok(score),
            Err(error) => {
                if !Cancelled::is_in(&error) {
                    self.context.reporter.warning(format!(
                        "CRF {:.2} 的{} VMAF 测量失败：{error:#}",
                        crf.as_f64(),
                        mode.label()
                    ));
                }
                Err(error)
            }
        }
    }

    fn full_spec_is_distinct(&self) -> bool {
        self.context.settings.is_reduced()
    }
}

/// 轮次行分数的口径标注：双口径测量显式标「同规格」，单口径不标。
#[expect(
    clippy::exhaustive_enums,
    reason = "口径二分是测量层的封闭概念，新增口径应强制 Journal 渲染处同步更新"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecLabel {
    /// 双口径：同规格与全规格是两次不同测量。
    Dual,
    /// 单口径：未降规格，同规格即全规格。
    Single,
}

/// 搜索日志适配器：把轮次、备注与警告转发给 Reporter。
#[derive(Debug)]
pub struct Journal<'a> {
    reporter: &'a Reporter,
    started_at: Instant,
    /// 轮次行分数的口径标注。
    spec_label: SpecLabel,
}

impl<'a> Journal<'a> {
    /// 用 Reporter、本文件起始时刻与口径标注构造日志适配器。
    pub fn new(reporter: &'a Reporter, started_at: Instant, spec_label: SpecLabel) -> Self {
        Self {
            reporter,
            started_at,
            spec_label,
        }
    }
}

impl SearchJournal for Journal<'_> {
    fn round(&mut self, record: RoundRecord) {
        // 端点探测显式标记，迭代轮不重复「迭代」二字；单口径下同规格即全口径。
        let kind = match record.kind {
            RoundKind::Endpoint => "端点 ",
            RoundKind::Iterative => "",
        };
        let spec = match self.spec_label {
            SpecLabel::Dual => "同规格",
            SpecLabel::Single => "VMAF",
        };

        self.reporter.stage_detail(
            Stage::CrfSearch,
            format!(
                "第 {round} 轮 · {kind}CRF {crf} · {spec} {score:.2} · 区间 [{low}, {high}]",
                round = record.round,
                crf = format_compact_decimal(record.crf.as_f64()),
                score = record.score,
                low = format_compact_decimal(record.range.low().as_f64()),
                high = format_compact_decimal(record.range.high().as_f64()),
            ),
            self.started_at.elapsed(),
        );
    }

    fn note(&mut self, message: &str) {
        self.reporter.note(message);
    }

    fn warning(&mut self, message: &str) {
        self.reporter.warning(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn all_samples_failing_is_an_error_not_a_none() {
        let crf = ConstantRateFactor::new(20.0).unwrap();
        let error = summarize_scores(&mut [], 3, crf, VmafMeasureMode::SameSpec).unwrap_err();
        assert!(
            error.to_string().contains("全部 3 个样本"),
            "错误信息要交代失败规模：{error:#}"
        );
    }

    #[test]
    fn partial_sample_failures_still_yield_a_score() {
        let crf = ConstantRateFactor::new(20.0).unwrap();
        let mut scores = [88.0, 90.0];
        let result = summarize_scores(&mut scores, 3, crf, VmafMeasureMode::SameSpec).unwrap();
        assert_eq!(result, Some(89.0), "部分失败应取剩余样本的中位数");
    }

    #[test]
    fn no_samples_yields_none_not_an_error() {
        let crf = ConstantRateFactor::new(20.0).unwrap();
        let result = summarize_scores(&mut [], 0, crf, VmafMeasureMode::SameSpec).unwrap();
        assert_eq!(result, None, "没有样本不是测量失败");
    }

    #[test]
    fn cache_reuses_the_same_crf_and_sample_across_modes() {
        let mut cache = SampleCache::default();
        let crf = ConstantRateFactor::new(20.0).unwrap();
        let path = PathBuf::from("sample_c20_s1.mp4");

        assert!(!cache.contains(crf, 0), "首次测量不应命中缓存");
        cache.insert(crf, 0, path.clone());

        // 同规格测完后切全规格：同一 (crf, index) 必须命中，且不改路径。
        assert!(cache.contains(crf, 0), "第二个口径应命中缓存");
        assert_eq!(cache.path(crf, 0), path);
    }

    #[test]
    fn cache_distinguishes_crf_and_sample_index() {
        let mut cache = SampleCache::default();
        let low = ConstantRateFactor::new(20.0).unwrap();
        let high = ConstantRateFactor::new(50.0).unwrap();
        cache.insert(low, 0, PathBuf::from("a.mp4"));

        assert!(!cache.contains(low, 1), "不同样本不能复用");
        assert!(!cache.contains(high, 0), "不同 CRF 不能复用");

        // 搜索回头重测端点时应命中原条目。
        cache.insert(low, 1, PathBuf::from("b.mp4"));
        cache.insert(high, 0, PathBuf::from("c.mp4"));
        assert_eq!(cache.path(low, 0), PathBuf::from("a.mp4"));
    }

    #[test]
    fn cache_drop_removes_all_cached_files() {
        // 副作用收敛在项目内：用 crate 根下的临时目录，不写系统临时目录。
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp-tests")
            .join(format!("sample-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let crf = ConstantRateFactor::new(20.0).unwrap();
        let first = dir.join("a.mp4");
        let second = dir.join("b.mp4");
        fs::write(&first, b"x").unwrap();
        fs::write(&second, b"y").unwrap();

        {
            let mut cache = SampleCache::default();
            cache.insert(crf, 0, first.clone());
            cache.insert(crf, 1, second.clone());
        }

        assert!(!first.exists(), "drop 应删除缓存文件");
        assert!(!second.exists(), "drop 应删除全部缓存文件");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discarding_a_failed_sample_keeps_cached_samples() {
        // 失败产物与已缓存样本是不同的 (crf, index) 路径；清理前者不能碰后者。
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp-tests")
            .join(format!("sample-discard-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let crf = ConstantRateFactor::new(20.0).unwrap();
        let cached = dir.join("sample_p1_s1c20.00.mp4");
        let partial = dir.join("sample_p1_s2c20.00.mp4");
        fs::write(&cached, b"ok").unwrap();
        fs::write(&partial, b"partial").unwrap();

        let mut cache = SampleCache::default();
        cache.insert(crf, 0, cached.clone());

        discard_failed_sample(&partial);

        assert!(!partial.exists(), "失败产物应被删除");
        assert!(cached.exists(), "已缓存样本不能受影响");
        assert_eq!(cache.path(crf, 0), cached, "缓存条目仍应指向原文件");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vmaf_command_composes_grain_in_both_inputs() {
        let sample = SceneSample::new(Duration::from_secs(10), Duration::from_secs(5));
        let command = build_vmaf_command(
            Path::new("source.mkv"),
            Path::new("sample.mkv"),
            &sample,
            "[0:v]setpts=PTS-STARTPTS[dist];[1:v]setpts=PTS-STARTPTS[ref]",
        );
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        // 完整参数序列锁定：-ss 必须夹在两个 -i 之间，-t 在 lavfi 之前；
        // 两路都不导出 film_grain side data（衡量颗粒合成后的最终观感）。
        assert_eq!(
            args,
            [
                "-hide_banner",
                "-nostats",
                "-an",
                "-sn",
                "-dn",
                "-i",
                "sample.mkv",
                "-ss",
                "10",
                "-i",
                "source.mkv",
                "-t",
                "5",
                "-lavfi",
                "[0:v]setpts=PTS-STARTPTS[dist];[1:v]setpts=PTS-STARTPTS[ref]",
                "-f",
                "null",
                "-",
            ]
        );
    }

    #[test]
    fn sample_command_preserves_the_source_frame_timing() {
        let sample = SceneSample::new(Duration::from_secs(10), Duration::from_secs(5));
        let command = build_sample_command(
            Path::new("source.mkv"),
            Path::new("sample.mp4"),
            &sample,
            Av1EncodeArgs::new(
                EncoderPreset::new(4).unwrap(),
                ConstantRateFactor::new(18.0).unwrap(),
                FilmGrain::new(8).unwrap(),
            ),
            Some("scale=1280:720:force_original_aspect_ratio=decrease"),
        );
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        // -fps_mode passthrough 必须在输出文件之前：它决定样本是否保留源的帧时序。
        let fps_mode = args
            .windows(2)
            .position(|pair| pair[0] == "-fps_mode" && pair[1] == "passthrough")
            .expect("样本编码必须保留源的帧时序");
        let output = args
            .iter()
            .position(|arg| arg == "sample.mp4")
            .expect("应带输出路径");
        assert!(fps_mode < output, "-fps_mode 必须在输出文件之前：{args:?}");

        // 缩放滤镜在 -fps_mode 之前，两者都是输出侧选项。
        let filter = args
            .iter()
            .position(|arg| arg == "-vf")
            .expect("应带缩放滤镜");
        assert!(filter < fps_mode, "{args:?}");
    }
}
