//! 终端仪表盘渲染：阶段进度、编码参数、逐阶段耗时与结束汇总。
//!
//! 布局按终端宽度自适应：宽屏双栏（左阶段、右参数），窄屏纵向堆叠。
//! 完整 ffmpeg 命令在汇总页始终原样输出；`verbose` 额外给出逐参数形式。

use anyhow::{Result, anyhow};
use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::{Attribute, Color, ResetColor, SetAttribute, SetForegroundColor};
use crossterm::terminal::{BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate, size};
use std::fmt::Write as _;
use std::fs;
use std::io::{BufWriter, IsTerminal, Write, stdout};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::display_width::{display_width, truncate_path, truncate_to_width};
use crate::format::format_duration_fixed;
use crate::process::failure_command;
use crate::progress::ProgressSnapshot;
use crate::report::{Event, JobParams, Reporter, Stage, SuccessReport};

/// 界面刷新间隔，同时决定转圈动画的帧率。
const RENDER_INTERVAL: Duration = Duration::from_millis(120);

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// 低于此宽度时参数区不再并排，改为纵向堆叠。
const TWO_COLUMN_MIN_WIDTH: usize = 100;

/// 终端界面配置：由 CLI 传入，控制详细程度与命令归档。
#[derive(Debug, Clone, Default)]
pub struct UiOptions {
    /// 汇总页始终追加「逐参数」命令展示块。
    pub verbose: bool,
    /// 把每个文件的完整 ffmpeg 命令逐行写入该文件。
    pub commands_file: Option<PathBuf>,
}

/// 终端仪表盘：持有事件发送端与渲染线程句柄。
#[derive(Debug)]
pub struct Ui {
    reporter: Reporter,
    renderer: JoinHandle<()>,
}

impl Ui {
    /// 启动渲染线程，返回可发送事件的界面句柄。
    pub fn install(queue: &[PathBuf], options: UiOptions) -> Self {
        let (sender, receiver) = channel();
        let renderer = spawn_renderer(receiver, queue.to_vec(), options);

        Self {
            reporter: Reporter::new(sender),
            renderer,
        }
    }

    /// 取事件发送端。
    pub fn reporter(&self) -> &Reporter {
        &self.reporter
    }

    /// 通知渲染线程收尾，并等待总结页输出完成。
    ///
    /// # Errors
    ///
    /// 渲染线程 panic 时返回错误。
    pub fn shutdown(self) -> Result<()> {
        self.reporter.send(Event::Finished);
        drop(self.reporter);

        self.renderer
            .join()
            .map_err(|_| anyhow!("终端界面线程异常退出"))
    }
}

fn spawn_renderer(
    receiver: Receiver<Event>,
    queue: Vec<PathBuf>,
    options: UiOptions,
) -> JoinHandle<()> {
    thread::spawn(move || {
        // 管道 / 重定向下不写光标控制序列与颜色，只输出纯文本总结。
        let interactive = stdout().is_terminal();
        let mut context = RenderContext::new(queue, interactive, options);
        let mut writer = BufWriter::new(stdout());
        let mut frame = 0usize;

        loop {
            match receiver.recv_timeout(RENDER_INTERVAL) {
                // 批次结束与发送端断开都意味着没有后续事件，渲染最后一张总结页即可。
                Ok(Event::Finished) | Err(RecvTimeoutError::Disconnected) => {
                    context.finished = true;
                    context.render(&mut writer, SPINNER[0]);
                    break;
                }
                Ok(event) => {
                    frame += 1;
                    context.apply(event);
                    context.render(&mut writer, SPINNER[frame % SPINNER.len()]);
                }
                Err(RecvTimeoutError::Timeout) => {
                    frame += 1;
                    context.render(&mut writer, SPINNER[frame % SPINNER.len()]);
                }
            }
        }

        let _ = writer.flush();
    })
}

/// 成功文件的完整汇总记录：结果 + 参数快照 + 逐阶段耗时。
#[derive(Debug)]
struct SuccessEntry {
    report: SuccessReport,
    params: JobParams,
    stage_times: Vec<(Stage, Duration)>,
}

/// 失败文件的完整汇总记录。
#[derive(Debug)]
struct FailureEntry {
    path: PathBuf,
    error: String,
    stage: Stage,
    params: JobParams,
    stage_times: Vec<(Stage, Duration)>,
}

#[derive(Debug)]
struct RenderContext {
    queue: Vec<PathBuf>,
    total: usize,
    success: usize,
    failed: usize,
    current_path: Option<PathBuf>,
    params: JobParams,
    stage: Option<Stage>,
    detail: Option<String>,
    progress: Option<ProgressSnapshot>,
    successes: Vec<SuccessEntry>,
    failures: Vec<FailureEntry>,
    warnings: Vec<String>,
    cancelled: bool,
    finished: bool,
    started_at: Instant,
    job_started_at: Option<Instant>,
    /// 进入上一个阶段时本文件已用时间，用于计算阶段耗时。
    previous_stage_elapsed: Option<Duration>,
    stage_times: Vec<(Stage, Duration)>,
    /// stdout 是否为终端；非终端只输出最终总结，不写控制序列与颜色。
    interactive: bool,
    options: UiOptions,
}

impl RenderContext {
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "渲染上下文的构造器，interactive 表示 stdout 是否为终端"
    )]
    fn new(queue: Vec<PathBuf>, interactive: bool, options: UiOptions) -> Self {
        let total = queue.len();

        Self {
            queue,
            total,
            success: 0,
            failed: 0,
            current_path: None,
            params: JobParams::default(),
            stage: None,
            detail: None,
            progress: None,
            successes: Vec::new(),
            failures: Vec::new(),
            warnings: Vec::new(),
            cancelled: false,
            finished: false,
            started_at: Instant::now(),
            job_started_at: None,
            previous_stage_elapsed: None,
            stage_times: Vec::new(),
            interactive,
            options,
        }
    }

    fn apply(&mut self, event: Event) {
        match event {
            Event::JobStarted(path) => self.begin_job(path),
            Event::Params(params) => self.params = params,
            Event::Stage {
                stage,
                detail,
                elapsed,
            } => {
                // 同一阶段的多次 detail 更新不重复计时；只在真正换阶段时结算。
                if self.stage != Some(stage) {
                    if let (Some(previous), Some(from)) = (self.stage, self.previous_stage_elapsed)
                    {
                        self.stage_times
                            .push((previous, elapsed.saturating_sub(from)));
                    }
                    self.previous_stage_elapsed = Some(elapsed);
                    self.stage = Some(stage);
                }
                self.detail = detail;
                self.progress = None;
            }
            Event::Note(note) => self.detail = Some(note),
            Event::Progress(snapshot) => self.progress = Some(snapshot),
            Event::JobCompleted { path, report } => {
                let job_elapsed = self.job_elapsed();
                self.finalize_stage_times(job_elapsed);
                // finish_job 会清空参数与阶段计时，必须先取快照再收尾。
                let params = std::mem::take(&mut self.params);
                let stage_times = std::mem::take(&mut self.stage_times);
                self.finish_job(&path);
                if let Some(report) = report {
                    self.successes.push(SuccessEntry {
                        report,
                        params,
                        stage_times,
                    });
                }
                self.success += 1;
            }
            Event::JobFailed { path, error, stage } => {
                let job_elapsed = self.job_elapsed();
                self.finalize_stage_times(job_elapsed);
                // finish_job 会清空参数与阶段计时，必须先取快照再收尾。
                let params = std::mem::take(&mut self.params);
                let stage_times = std::mem::take(&mut self.stage_times);
                self.finish_job(&path);
                self.failures.push(FailureEntry {
                    path: path.clone(),
                    error,
                    stage,
                    params,
                    stage_times,
                });
                self.failed += 1;
            }
            Event::Warning(message) => self.warnings.push(message),
            Event::Cancelled => self.cancelled = true,
            Event::Finished => self.finished = true,
        }
    }

    fn job_elapsed(&self) -> Duration {
        self.job_started_at
            .map_or(Duration::ZERO, |started| started.elapsed())
    }

    fn finalize_stage_times(&mut self, job_elapsed: Duration) {
        if let (Some(stage), Some(from)) = (self.stage, self.previous_stage_elapsed.take()) {
            self.stage_times
                .push((stage, job_elapsed.saturating_sub(from)));
        }
    }

    fn begin_job(&mut self, path: PathBuf) {
        self.current_path = Some(path);
        self.params = JobParams::default();
        self.stage = None;
        self.detail = None;
        self.progress = None;
        self.job_started_at = Some(Instant::now());
        self.previous_stage_elapsed = None;
        self.stage_times.clear();
    }

    fn finish_job(&mut self, path: &Path) {
        if let Some(index) = self
            .queue
            .iter()
            .position(|queued| queued.as_path() == path)
        {
            self.queue.swap_remove(index);
        }

        self.current_path = None;
        self.params = JobParams::default();
        self.stage = None;
        self.detail = None;
        self.progress = None;
        self.job_started_at = None;
        self.previous_stage_elapsed = None;
        self.stage_times.clear();
    }

    fn done(&self) -> usize {
        self.success + self.failed
    }

    fn render<W: Write>(&self, writer: &mut W, spinner: &str) {
        if self.interactive {
            let _ = queue!(
                writer,
                BeginSynchronizedUpdate,
                MoveTo(0, 0),
                Clear(ClearType::FromCursorDown),
            );
        }

        if self.finished {
            self.render_summary(writer);
        } else if self.interactive {
            self.render_dashboard(writer, spinner);
        }

        if self.interactive {
            let _ = queue!(writer, EndSynchronizedUpdate);
        }
        let _ = writer.flush();
    }

    fn render_dashboard<W: Write>(&self, writer: &mut W, spinner: &str) {
        let width = terminal_width();
        let rule = "─".repeat(width);
        let header = format!(
            "media-box · {}/{} · 已用 {}{}",
            self.done(),
            self.total,
            format_duration_fixed(self.started_at.elapsed()),
            if self.cancelled { " · 已取消" } else { "" },
        );

        styled(writer, self.interactive, Color::Cyan, true, &header);
        styled(writer, self.interactive, Color::DarkGrey, false, &rule);

        // 输入 / 输出：路径中段省略，保留文件名。
        let name = self.current_name();
        let input_line = format!("输入  {}", truncate_path(&name, width.saturating_sub(8)));
        styled(writer, self.interactive, Color::White, false, &input_line);

        if let Some(output) = self.params.output.as_deref() {
            let output_line = format!(
                "输出  {}",
                truncate_path(&output.display().to_string(), width.saturating_sub(8))
            );
            styled(writer, self.interactive, Color::White, false, &output_line);
        }

        styled(writer, self.interactive, Color::DarkGrey, false, &rule);

        // 阶段行与参数行按宽度决定并排或堆叠。
        let stage_lines = self.stage_lines(spinner);
        let param_lines = self.param_lines();

        if width >= TWO_COLUMN_MIN_WIDTH {
            let right_width = 36usize.min(width / 3).max(24);
            let left_width = width.saturating_sub(right_width + 3);
            self.render_two_columns(writer, &stage_lines, &param_lines, left_width, "编码参数");
        } else {
            for (text, color, bold) in &stage_lines {
                styled(writer, self.interactive, *color, *bold, text);
            }
            styled(writer, self.interactive, Color::DarkGrey, false, "编码参数");
            for (text, color, bold) in &param_lines {
                styled(writer, self.interactive, *color, *bold, text);
            }
        }

        styled(writer, self.interactive, Color::DarkGrey, false, &rule);

        if let Some(progress) = &self.progress {
            let bar_width = 20usize.min(width.saturating_sub(50)).max(8);
            let percentage = format!("{:>5.1}%", progress.percentage());
            let eta = progress
                .eta()
                .map_or_else(|| "--:--:--:--".to_owned(), format_duration_fixed);
            let line = format!(
                "{} {percentage}  已用 {}  剩余 {eta}",
                progress_bar(progress.percentage(), bar_width),
                format_duration_fixed(progress.elapsed()),
            );
            styled(writer, self.interactive, Color::Yellow, false, &line);
        }

        let pending = self
            .queue
            .len()
            .saturating_sub(usize::from(self.current_path.is_some()));
        let mut footer = format!(
            "成功 {} · 失败 {} · 待处理 {pending} · 已用 {}",
            self.success,
            self.failed,
            format_duration_fixed(self.started_at.elapsed()),
        );

        if !self.warnings.is_empty() {
            let _ = write!(footer, " · 警告 {}", self.warnings.len());
        }

        styled(writer, self.interactive, Color::DarkGrey, false, &footer);

        if !self.cancelled {
            styled(
                writer,
                self.interactive,
                Color::DarkGrey,
                false,
                "按 Ctrl+C 取消；再按一次强制退出",
            );
        }
    }

    /// 生成阶段行：`标记 名称 耗时 · 详情`。
    fn stage_lines(&self, spinner: &str) -> Vec<(String, Color, bool)> {
        let elapsed_now = self.job_elapsed();

        Stage::ALL
            .iter()
            .map(|&stage| {
                let active = self.stage == Some(stage);
                let completed = self.stage.is_some_and(|current| stage < current);
                let (marker, color, bold) = if active {
                    (spinner, Color::Yellow, true)
                } else if completed {
                    ("✓", Color::Green, false)
                } else {
                    ("·", Color::DarkGrey, false)
                };

                let mut text = format!("{marker} {}", stage.label());

                let stage_elapsed = if active {
                    self.previous_stage_elapsed
                        .map_or(elapsed_now, |from| elapsed_now.saturating_sub(from))
                } else {
                    self.stage_times
                        .iter()
                        .find(|(recorded, _)| *recorded == stage)
                        .map_or(Duration::ZERO, |(_, duration)| *duration)
                };
                if stage_elapsed > Duration::ZERO {
                    let _ = write!(text, "  {}", format_short_duration(stage_elapsed));
                }

                if active && let Some(detail) = &self.detail {
                    let _ = write!(text, " · {detail}");
                }

                (text, color, bold)
            })
            .collect()
    }

    /// 生成参数行：preset / VMAF / film-grain / CRF / 分辨率 / 帧率。
    fn param_lines(&self) -> Vec<(String, Color, bool)> {
        let fields = [
            ("preset", self.params.preset.map(|value| value.to_string())),
            (
                "VMAF 目标",
                self.params.vmaf.map(|value| format!("{value:.1}")),
            ),
            (
                "film-grain",
                self.params.film_grain.map(|value| value.to_string()),
            ),
            ("CRF", self.params.crf.map(|value| format!("{value:.2}"))),
            ("分辨率", self.params.resolution.clone()),
            ("帧率", self.params.fps.clone()),
        ];

        fields
            .into_iter()
            .map(|(label, value)| {
                let text = format!(
                    "{} {}",
                    pad_to_width(label, 12),
                    value.unwrap_or_else(|| "—".to_owned())
                );
                (text, Color::Grey, false)
            })
            .collect()
    }

    fn render_two_columns<W: Write>(
        &self,
        writer: &mut W,
        left: &[(String, Color, bool)],
        right: &[(String, Color, bool)],
        left_width: usize,
        right_title: &str,
    ) {
        styled(
            writer,
            self.interactive,
            Color::DarkGrey,
            false,
            &format!("  {right_title}"),
        );

        for index in 0..left.len().max(right.len()) {
            let (left_text, left_color, left_bold) = left.get(index).map_or_else(
                || (String::new(), Color::DarkGrey, false),
                |(text, color, bold)| (truncate_to_width(text, left_width), *color, *bold),
            );
            let right_text = right
                .get(index)
                .map_or(String::new(), |(text, _, _)| text.clone());

            if self.interactive {
                let _ = queue!(writer, SetForegroundColor(left_color));
                if left_bold {
                    let _ = queue!(writer, SetAttribute(Attribute::Bold));
                }
            }
            let _ = write!(writer, "  {}", pad_to_width(&left_text, left_width));
            if self.interactive {
                let _ = queue!(writer, SetAttribute(Attribute::Reset), ResetColor);
            }

            let _ = write!(writer, " │ ");
            styled(writer, self.interactive, Color::Grey, false, &right_text);
        }
    }

    fn render_summary<W: Write>(&self, writer: &mut W) {
        let width = terminal_width();
        let rule = "─".repeat(width);
        let header = format!(
            "media-box · 完成  · 已用 {}{}",
            format_duration_fixed(self.started_at.elapsed()),
            if self.cancelled { " · 已取消" } else { "" },
        );

        styled(writer, self.interactive, Color::Cyan, true, &header);
        styled(writer, self.interactive, Color::DarkGrey, false, &rule);
        styled(
            writer,
            self.interactive,
            Color::DarkGrey,
            false,
            &format!(
                "成功 {} · 失败 {} · 未处理 {}",
                self.success,
                self.failed,
                self.queue.len()
            ),
        );
        let _ = writeln!(writer);

        if !self.successes.is_empty() {
            styled(writer, self.interactive, Color::Green, true, "=== 成功 ===");
            for entry in &self.successes {
                self.render_success_entry(writer, entry, width);
            }
            let _ = writeln!(writer);
        }

        if !self.failures.is_empty() {
            styled(writer, self.interactive, Color::Red, true, "=== 失败 ===");
            for entry in &self.failures {
                Self::render_failure_entry(writer, entry, width);
            }
            let _ = writeln!(writer);
        }

        if !self.warnings.is_empty() {
            styled(
                writer,
                self.interactive,
                Color::Yellow,
                true,
                "=== 警告 ===",
            );
            for warning in &self.warnings {
                let _ = writeln!(writer, "{warning}");
            }
            let _ = writeln!(writer);
        }

        if !self.queue.is_empty() {
            styled(
                writer,
                self.interactive,
                Color::DarkGrey,
                true,
                "=== 已取消/未处理 ===",
            );
            for path in &self.queue {
                let _ = writeln!(
                    writer,
                    "{}",
                    truncate_path(&path.display().to_string(), width)
                );
            }
        }

        self.write_commands_file(writer);
    }

    fn render_success_entry<W: Write>(&self, writer: &mut W, entry: &SuccessEntry, width: usize) {
        let report = &entry.report;
        let _ = writeln!(
            writer,
            "✓ {}",
            truncate_path(
                &report.src_path().display().to_string(),
                width.saturating_sub(3)
            )
        );
        let _ = writeln!(
            writer,
            "  输出  {}",
            truncate_path(
                &report.output_path().display().to_string(),
                width.saturating_sub(9)
            )
        );

        Self::render_param_summary(writer, &entry.params, width);
        Self::render_stage_times(writer, &entry.stage_times, entry.report.compress_duration());

        let src = report.src_size();
        let output = report.output_size();
        let _ = writeln!(
            writer,
            "  体积  {} → {}  {}  |  源时长 {}  |  总耗时 {}",
            src,
            output,
            ratio_arrow(percentage_of(src.as_u64(), output.as_u64())),
            format_duration_fixed(report.src_duration()),
            format_duration_fixed(report.compress_duration()),
        );

        self.render_command(writer, report.ffmpeg_command(), width);
        let _ = writeln!(writer);
    }

    fn render_failure_entry<W: Write>(writer: &mut W, entry: &FailureEntry, width: usize) {
        let _ = writeln!(
            writer,
            "✗ {}  （失败于 {}）",
            truncate_path(&entry.path.display().to_string(), width.saturating_sub(24)),
            entry.stage.label(),
        );

        Self::render_param_summary(writer, &entry.params, width);
        Self::render_stage_times(writer, &entry.stage_times, Duration::ZERO);

        // 错误文本首行在 ffmpeg 失败时为完整命令，其后是多行 stderr：
        // 逐行缩进，不整体截断。非子进程失败则没有命令行。
        for line in entry.error.lines() {
            let _ = writeln!(writer, "  错误  {line}");
        }
        let _ = writeln!(writer);
    }

    fn render_param_summary<W: Write>(writer: &mut W, params: &JobParams, width: usize) {
        let fields = [
            ("preset", params.preset.map(|value| value.to_string())),
            ("VMAF", params.vmaf.map(|value| format!("{value:.1}"))),
            (
                "film-grain",
                params.film_grain.map(|value| value.to_string()),
            ),
            ("CRF", params.crf.map(|value| format!("{value:.2}"))),
            ("分辨率", params.resolution.clone()),
            ("帧率", params.fps.clone()),
        ];

        let parts = fields
            .into_iter()
            .map(|(label, value)| format!("{label} {}", value.unwrap_or_else(|| "—".to_owned())))
            .collect::<Vec<_>>()
            .join(" · ");

        let _ = writeln!(
            writer,
            "  参数  {}",
            truncate_to_width(&parts, width.saturating_sub(8))
        );
    }

    fn render_stage_times<W: Write>(
        writer: &mut W,
        stage_times: &[(Stage, Duration)],
        total: Duration,
    ) {
        if stage_times.is_empty() {
            return;
        }

        let parts = stage_times
            .iter()
            .map(|(stage, duration)| {
                format!("{} {}", stage.label(), format_short_duration(*duration))
            })
            .collect::<Vec<_>>()
            .join(" · ");
        let _ = writeln!(
            writer,
            "  耗时  {parts}（合计 {}）",
            format_short_duration(total)
        );
    }

    fn render_command<W: Write>(&self, writer: &mut W, command: &str, width: usize) {
        // 完整单行：终端自然软换行，复制后可直接重放。
        let _ = writeln!(writer, "  命令  {command}");

        if !self.options.verbose && !command_requires_breakdown(command, width) {
            return;
        }

        // 逐参数展示：仅作阅读辅助，不省略路径。
        let _ = writeln!(writer, "  命令（逐参数，展示用；复制请用上方单行）");
        let args = split_command(command);
        for (index, arg) in args.iter().enumerate() {
            let label = if index == 0 { "" } else { "        " };
            let _ = writeln!(writer, "  {label}{arg}");
        }
    }

    fn write_commands_file<W: Write>(&self, writer: &mut W) {
        let Some(path) = self.options.commands_file.as_deref() else {
            return;
        };

        let mut lines = Vec::with_capacity(self.successes.len() + self.failures.len());
        for entry in &self.successes {
            lines.push(format!(
                "# {}\n{}",
                entry.report.src_path().display(),
                entry.report.ffmpeg_command()
            ));
        }
        for entry in &self.failures {
            if let Some(command) = failure_command(&entry.error) {
                lines.push(format!("# {}\n{}", entry.path.display(), command));
            }
        }

        if lines.is_empty() {
            return;
        }

        let mut content = lines.join("\n");
        content.push('\n');

        // 不静默覆盖已存在的归档；写入失败也要在汇总页可见。
        let result = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .and_then(|mut file| file.write_all(content.as_bytes()));
        if let Err(error) = result {
            let warning = format!("警告：命令归档写入失败（{}）：{error}", path.display());
            styled(writer, self.interactive, Color::Yellow, true, &warning);
        }
    }

    fn current_name(&self) -> String {
        self.current_path
            .as_deref()
            .map_or_else(|| String::from("等待中"), |path| path.display().to_string())
    }
}

/// 是否需要追加逐参数展示：命令显示宽度超过终端宽度时自动追加。
fn command_requires_breakdown(command: &str, width: usize) -> bool {
    display_width(command) + 8 > width
}

/// 把展示串按空格拆成参数，去掉仅用于消除歧义的双引号。
fn split_command(command: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for character in command.chars() {
        match character {
            '"' => in_quotes = !in_quotes,
            ' ' if !in_quotes => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(character),
        }
    }

    if !current.is_empty() {
        args.push(current);
    }
    args
}

#[expect(
    clippy::fn_params_excessive_bools,
    reason = "渲染辅助函数，bold 只是排版开关，抽出枚举反而更绕"
)]
fn styled<W: Write>(writer: &mut W, interactive: bool, color: Color, bold: bool, text: &str) {
    if interactive {
        let _ = queue!(writer, SetForegroundColor(color));
        if bold {
            let _ = queue!(writer, SetAttribute(Attribute::Bold));
        }
    }

    let _ = writeln!(writer, "{text}");

    if interactive {
        let _ = queue!(writer, SetAttribute(Attribute::Reset), ResetColor);
    }
}

/// 按显示宽度右侧补空格，避免 CJK 字符导致列错位。
fn pad_to_width(text: &str, width: usize) -> String {
    let used = display_width(text);
    format!("{text}{}", " ".repeat(width.saturating_sub(used)))
}

/// 终端宽度：不设上限，占满可用列；极窄终端保底 40 列。
fn terminal_width() -> usize {
    size().map_or(100, |(width, _)| {
        usize::from(width).saturating_sub(1).max(40)
    })
}

/// 紧凑时长：不足 1 分钟显示秒，否则显示分/秒或时/分。
fn format_short_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 3_600 {
        format!("{}h{:02}m", seconds / 3_600, (seconds % 3_600) / 60)
    } else if seconds >= 60 {
        format!("{}m{:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

/// 进度条：填充格与空格格各占一列。
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "百分比已钳制在 0..=100，width 由终端列数派生且受控在几十列，精度损失不可见"
)]
fn progress_bar(percentage: f32, width: usize) -> String {
    let clamped = percentage.clamp(0.0, 100.0);
    let filled = (clamped / 100.0 * width as f32).round() as usize;
    let filled = filled.min(width);
    format!("[{}{}]", "█".repeat(filled), "░".repeat(width - filled))
}

/// 占比（0-100），分母为 0 时返回 100。
#[expect(
    clippy::as_conversions,
    clippy::cast_precision_loss,
    reason = "仅用于展示体积百分比，u64 超过 2^53 的体积在 f64 中的误差不可见"
)]
fn percentage_of(total: u64, part: u64) -> f64 {
    if total == 0 {
        return 100.0;
    }
    part as f64 / total as f64 * 100.0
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
    use crate::byte_size::ByteSize;

    #[test]
    fn completion_captures_params_and_stage_times_before_clearing() {
        let path = PathBuf::from("a.mkv");
        let mut context = RenderContext::new(vec![path.clone()], false, UiOptions::default());

        context.apply(Event::JobStarted(path.clone()));
        context.apply(Event::Params(JobParams {
            preset: Some(6),
            crf: Some(23.5),
            ..JobParams::default()
        }));
        context.apply(Event::Stage {
            stage: Stage::Metadata,
            detail: None,
            elapsed: Duration::ZERO,
        });
        context.apply(Event::Stage {
            stage: Stage::Encode,
            detail: None,
            elapsed: Duration::from_secs(2),
        });
        context.apply(Event::JobCompleted {
            path: path.clone(),
            report: Some(SuccessReport::new(
                path,
                PathBuf::from("a.mp4"),
                ByteSize::b(1_000),
                ByteSize::b(200),
                Duration::from_secs(10),
                Duration::from_secs(3),
                "ffmpeg -i a.mkv".to_owned(),
            )),
        });

        assert_eq!(context.successes.len(), 1, "完成事件应产生一条成功记录");
        assert_eq!(
            context.successes[0].params.preset,
            Some(6),
            "参数快照不能被 finish_job 清空"
        );
        assert_eq!(
            context.successes[0].params.crf,
            Some(23.5),
            "CRF 快照不能被 finish_job 清空"
        );
        assert_eq!(
            context.successes[0].stage_times.len(),
            2,
            "两个阶段的耗时都应保留"
        );
    }

    #[test]
    fn size_reduction_shows_saved_percentage() {
        // 源 1000 → 输出 200：节省 80%，不是 20%。
        let shown = ratio_arrow(percentage_of(1_000, 200));
        assert!(shown.contains("80.0%"), "应显示节省 80%：{shown}");
        assert!(!shown.contains("20.0%"), "不应显示 20%：{shown}");
    }

    #[test]
    fn split_command_keeps_quoted_path_together() {
        let args = split_command("ffmpeg -i \"my video.mkv\" -f null -");
        assert_eq!(args, ["ffmpeg", "-i", "my video.mkv", "-f", "null", "-"]);
    }

    #[test]
    fn progress_bar_fills_expected_cells() {
        assert_eq!(progress_bar(50.0, 10), "[█████░░░░░]");
        assert_eq!(progress_bar(150.0, 4), "[████]");
    }

    #[test]
    fn short_duration_scales_units() {
        assert_eq!(format_short_duration(Duration::from_secs(5)), "5s");
        assert_eq!(format_short_duration(Duration::from_secs(65)), "1m05s");
        assert_eq!(format_short_duration(Duration::from_secs(3_725)), "1h02m");
    }
}
