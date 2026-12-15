//! 流水线阶段定义与成功 / 失败 / 警告报告模型。

use crate::byte_size::ByteSize;
use crate::encoder::GopMode;
use crate::format::format_duration_fixed;
use crate::progress::ProgressSnapshot;
use crate::value::{ConstantRateFactor, EncoderPreset, FilmGrain, VmafScore};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;

/// 一次压缩任务的当前参数快照。
///
/// 各字段按流水线推进逐步填入：`preset` / `vmaf` / `resolution` / `fps` 在文件开始时即可确定，
/// `film_grain` 在颗粒分析后确定，`crf` 与 `output` 在搜索结束 / 编码前确定。
/// 渲染方按「整体替换」处理，未填入的字段显示 `—`。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobParams {
    /// SVT-AV1 preset。
    pub preset: Option<EncoderPreset>,
    /// 目标 VMAF 分数。
    pub vmaf: Option<VmafScore>,
    /// 关键帧策略（GOP 模式）。
    pub gop: Option<GopMode>,
    /// 分辨率映射（如 `3840x2160 → 1920x1080`）。
    pub resolution: Option<String>,
    /// 帧率映射（如 `60 → 30`），未降帧时为「跟随源（23.976）」形式。
    pub fps: Option<String>,
    /// YDIF 分析得到的 film-grain 强度。
    pub film_grain: Option<FilmGrain>,
    /// 搜索中 / 最终选定的 CRF。
    pub crf: Option<ConstantRateFactor>,
    /// CRF 的确定依据，如「同规格 89.20 ≥ 目标 88」。
    /// 展示时拼在 CRF 数值之后；右栏按内容自适应宽度，放不下才截断。
    /// 搜索未结束或早期失败时为空。
    pub crf_basis: Option<String>,
    /// 输出文件路径。
    pub output: Option<PathBuf>,
}

impl JobParams {
    /// 供终端展示的字段表，仪表盘与汇总共用同一来源，避免两处格式漂移。
    pub fn display_fields(&self) -> Vec<(&'static str, Option<String>)> {
        vec![
            ("preset", self.preset.map(|value| value.as_u8().to_string())),
            ("VMAF 目标", self.vmaf.map(format_vmaf)),
            ("关键帧", self.gop.map(|value| value.label().to_owned())),
            (
                "film-grain",
                self.film_grain.map(|value| value.as_u8().to_string()),
            ),
            (
                "CRF",
                self.crf.map(|value| match &self.crf_basis {
                    Some(basis) => format!("{:.2} · {basis}", value.as_f64()),
                    None => format_crf_value(value),
                }),
            ),
            ("分辨率", self.resolution.clone()),
            ("帧率", self.fps.clone()),
        ]
    }

    /// 默认（精简）模式的核心字段表：preset、目标 VMAF、CRF 数值与分辨率/帧率。
    /// 不含关键帧策略、film-grain 与 CRF 依据；全量字段见 `display_fields`。
    pub fn compact_fields(&self) -> Vec<(&'static str, Option<String>)> {
        vec![
            ("preset", self.preset.map(|value| value.as_u8().to_string())),
            ("VMAF 目标", self.vmaf.map(format_vmaf)),
            ("CRF", self.crf.map(format_crf_value)),
            ("分辨率", self.resolution.clone()),
            ("帧率", self.fps.clone()),
        ]
    }
}

/// VMAF 分数的展示格式：一位小数。仪表盘与汇总共用。
fn format_vmaf(value: VmafScore) -> String {
    format!("{:.1}", value.as_f64())
}

/// CRF 数值的展示格式：两位小数、不含依据。依据拼接只在 `display_fields` 里做。
fn format_crf_value(value: ConstantRateFactor) -> String {
    format!("{:.2}", value.as_f64())
}

/// 单个视频的流水线阶段，枚举顺序即执行顺序。
#[expect(
    clippy::exhaustive_enums,
    reason = "阶段集合与 UI 严格同源，新增阶段应强制所有渲染与调度处同步更新"
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// 读取元数据（分辨率、帧率、时长、体积）。
    #[default]
    Metadata,
    /// 场景切点检测与样本规划。
    SceneSampling,
    /// 颗粒强度（YDIF）分析。
    FilmGrain,
    /// CRF 搜索与 VMAF 测量。
    CrfSearch,
    /// 按选定 CRF 正式编码。
    Encode,
}

impl Stage {
    /// 全部阶段，按执行顺序排列。
    pub const ALL: [Stage; 5] = [
        Stage::Metadata,
        Stage::SceneSampling,
        Stage::FilmGrain,
        Stage::CrfSearch,
        Stage::Encode,
    ];

    /// 阶段在终端界面上显示的名称。
    pub fn label(self) -> &'static str {
        match self {
            Self::Metadata => "读取元数据",
            Self::SceneSampling => "场景采样",
            Self::FilmGrain => "颗粒强度分析",
            Self::CrfSearch => "CRF 搜索",
            Self::Encode => "正式编码",
        }
    }
}

/// 单个视频的压缩结果摘要：体积变化、耗时与实际执行的 ffmpeg 命令。
#[derive(Debug, Clone)]
pub struct SuccessReport {
    src_path: PathBuf,
    output_path: PathBuf,
    src_size: ByteSize,
    output_size: ByteSize,
    src_duration: Duration,
    compress_duration: Duration,
    ffmpeg_command: String,
}

impl SuccessReport {
    /// 构造成功报告。
    pub fn new(
        src_path: PathBuf,
        output_path: PathBuf,
        src_size: ByteSize,
        output_size: ByteSize,
        src_duration: Duration,
        compress_duration: Duration,
        ffmpeg_command: String,
    ) -> Self {
        Self {
            src_path,
            output_path,
            src_size,
            output_size,
            src_duration,
            compress_duration,
            ffmpeg_command,
        }
    }

    /// 源视频路径。
    pub fn src_path(&self) -> &Path {
        &self.src_path
    }

    /// 输出视频路径。
    pub fn output_path(&self) -> &Path {
        &self.output_path
    }

    /// 实际执行的完整 ffmpeg 命令，不截断。
    pub fn ffmpeg_command(&self) -> &str {
        &self.ffmpeg_command
    }

    /// 源体积。
    pub fn src_size(&self) -> ByteSize {
        self.src_size
    }

    /// 输出体积。
    pub fn output_size(&self) -> ByteSize {
        self.output_size
    }

    /// 源视频时长。
    pub fn src_duration(&self) -> Duration {
        self.src_duration
    }

    /// 压缩总耗时（含搜索）。
    pub fn compress_duration(&self) -> Duration {
        self.compress_duration
    }

    /// 体积变化的展示文本（节省 / 增大 / 不变），供汇总页复用。
    pub fn size_ratio(&self) -> String {
        ratio_arrow(self.output_src_size_percentage())
    }

    fn output_src_size_percentage(&self) -> f64 {
        let src = self.src_size.as_u64();

        if src == 0 {
            return 100.0;
        }

        #[expect(
            clippy::as_conversions,
            clippy::cast_precision_loss,
            reason = "仅用于展示百分比，u64 超过 2^53 的体积在 f64 中的误差不可见"
        )]
        let percentage = self.output_size.as_u64() as f64 / src as f64 * 100.0;
        percentage
    }

    fn compress_src_duration_percentage(&self) -> f64 {
        if self.src_duration.is_zero() {
            return 100.0;
        }

        self.compress_duration.div_duration_f64(self.src_duration) * 100.0
    }
}

impl fmt::Display for SuccessReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{}", self.ffmpeg_command)?;
        writeln!(
            f,
            "{} → {}  |  {}  |  {} → {}  |  {}",
            self.src_size,
            self.output_size,
            ratio_arrow(self.output_src_size_percentage()),
            format_duration_fixed(self.src_duration),
            format_duration_fixed(self.compress_duration),
            ratio_arrow(self.compress_src_duration_percentage()),
        )
    }
}

/// 流水线事件：阶段推进、进度、结果与汇总，由 Reporter 发送给渲染方。
#[expect(
    clippy::exhaustive_enums,
    reason = "事件集合由本库与终端渲染层共同约定，新增事件应强制渲染层同步处理"
)]
#[derive(Debug)]
pub enum Event {
    /// 开始处理某个文件。
    JobStarted(PathBuf),
    /// 参数快照更新（整体替换），按流水线推进多次发送。
    Params(JobParams),
    /// 切换阶段，`detail` 是阶段行上的附加说明，`elapsed` 是进入该阶段时本文件已用时间。
    Stage {
        /// 当前阶段。
        stage: Stage,
        /// 附加说明，如「CRF 32.00 · 样本 2/3」。
        detail: Option<String>,
        /// 进入该阶段时本文件已用时间，用于逐阶段耗时统计。
        elapsed: Duration,
    },
    /// 阶段内的临时说明，只影响当前阶段行。
    Note(String),
    /// 一次进度快照。
    Progress(ProgressSnapshot),
    /// 单个文件处理完成，`report` 为 `None` 表示未产生新文件（如已跳过）。
    JobCompleted {
        /// 源文件路径。
        path: PathBuf,
        /// 成功摘要。
        report: Option<SuccessReport>,
    },
    /// 单个文件处理失败。
    JobFailed {
        /// 源文件路径。
        path: PathBuf,
        /// 用户可读的错误文本。
        error: String,
        /// 失败阶段实际执行的完整命令（非子进程失败为 `None`），供命令归档直读。
        command: Option<String>,
        /// 发生失败的阶段。
        stage: Stage,
    },
    /// 一条不中断处理的警告。
    Warning(String),
    /// 用户取消了整个批次。
    Cancelled,
    /// 批次结束。
    Finished,
}

/// 事件发送方：把压缩过程中的状态变化发给 UI。
#[derive(Debug, Clone)]
pub struct Reporter {
    sender: Sender<Event>,
}

impl Reporter {
    /// 用事件通道构造 Reporter。
    pub fn new(sender: Sender<Event>) -> Self {
        Self { sender }
    }

    /// 通知开始处理某个文件。
    pub fn job_started(&self, path: &Path) {
        self.send(Event::JobStarted(path.to_path_buf()));
    }

    /// 更新当前文件的参数快照（整体替换）。
    pub fn params(&self, params: JobParams) {
        self.send(Event::Params(params));
    }

    /// 切换当前阶段（不带附加说明）。
    pub fn stage(&self, stage: Stage, elapsed: Duration) {
        self.send(Event::Stage {
            stage,
            detail: None,
            elapsed,
        });
    }

    /// 切换当前阶段并附带说明文字。
    pub fn stage_detail(&self, stage: Stage, detail: impl Into<String>, elapsed: Duration) {
        self.send(Event::Stage {
            stage,
            detail: Some(detail.into()),
            elapsed,
        });
    }

    /// 阶段内的临时说明（例如“区间已达标”），只影响当前阶段行的附加文字。
    pub fn note(&self, message: impl Into<String>) {
        self.send(Event::Note(message.into()));
    }

    /// 上报一次进度快照。
    pub fn progress(&self, snapshot: ProgressSnapshot) {
        self.send(Event::Progress(snapshot));
    }

    /// 上报一条警告（不中断处理）。
    pub fn warning(&self, message: impl Into<String>) {
        self.send(Event::Warning(message.into()));
    }

    /// 通知某个文件处理完成。
    pub fn job_completed(&self, path: PathBuf, report: Option<SuccessReport>) {
        self.send(Event::JobCompleted { path, report });
    }

    /// 通知某个文件处理失败。
    pub fn job_failed(
        &self,
        path: PathBuf,
        error: impl Into<String>,
        command: Option<String>,
        stage: Stage,
    ) {
        self.send(Event::JobFailed {
            path,
            error: error.into(),
            command,
            stage,
        });
    }

    /// 通知用户取消了批次。
    pub fn cancelled(&self) {
        self.send(Event::Cancelled);
    }

    /// 发送任意事件；接收端已关闭时静默丢弃。
    pub fn send(&self, event: Event) {
        let _ = self.sender.send(event);
    }
}

/// 箭头 + 变化幅度：节省 → "↓ 54.8%"，增大 → "↑ 12.0%"，不变 → "=  0.0%"。
fn ratio_arrow(current_pct: f64) -> String {
    let saved = 100.0 - current_pct;
    let (symbol, percentage) = if saved > 0.0 {
        ("↓", saved)
    } else if saved < 0.0 {
        ("↑", -saved)
    } else {
        ("=", 0.0)
    };

    format!("{symbol}{percentage:>5.1}%")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_ratio_shows_saved_percentage() {
        // 源 1000 → 输出 200：节省 80%，不是 20%。
        let report = SuccessReport::new(
            PathBuf::from("a.mkv"),
            PathBuf::from("a.mp4"),
            ByteSize::b(1_000),
            ByteSize::b(200),
            Duration::from_secs(10),
            Duration::from_secs(3),
            "ffmpeg".to_owned(),
        );
        let shown = report.size_ratio();
        assert!(shown.contains("80.0%"), "应显示节省 80%：{shown}");
        assert!(!shown.contains("20.0%"), "不应显示 20%：{shown}");
    }
}
