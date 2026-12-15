//! 子进程输出读取：按流分发行、限制缓冲，带取消轮询。

use crate::interrupter::{Cancelled, Canceller};
use anyhow::{Context, Result};
use std::fmt;
use std::io::{BufReader, Read};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// 子进程输出的轮询间隔，决定取消的响应延迟。
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// 保留的 stderr 行数上限；超出后丢弃最旧的行。
const MAX_STDERR_LINES: usize = 200;

/// 单行字节上限；超长行被截断，避免 `read_until` 让缓冲无限增长。
const MAX_LINE_BYTES: usize = 64 * 1024;

/// 子进程输出的流。
#[expect(
    clippy::exhaustive_enums,
    reason = "只有 stdout / stderr 两路，新增流会改变行读取协议"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    /// 标准输出。
    Stdout,
    /// 标准错误。
    Stderr,
}

struct Line {
    stream: Stream,
    text: String,
}

/// 子进程执行结果：退出状态、保留的 stderr 行与实际执行的命令。
#[derive(Debug)]
pub struct ProcessOutput {
    status: ExitStatus,
    stderr_lines: Vec<String>,
    command: String,
}

impl ProcessOutput {
    /// 退出码是否为 0。
    pub fn success(&self) -> bool {
        self.status.success()
    }

    /// 保留的 stderr 行（上限 `MAX_STDERR_LINES`）。
    pub fn stderr_lines(&self) -> &[String] {
        &self.stderr_lines
    }

    /// 实际执行的完整命令（不截断），供失败汇报定位。
    pub fn command(&self) -> &str {
        &self.command
    }

    /// 失败的结构化描述：完整命令与诊断细节。
    pub fn failure(&self) -> ProcessFailure {
        ProcessFailure {
            command: self.command.clone(),
            detail: failure_detail(self.status.code(), &self.stderr_lines),
        }
    }
}

/// 子进程失败：保留结构化命令与诊断细节，展示文案由 `Display` 生成。
///
/// 作为 anyhow 错误链的一环上抛，调用方用 [`failure_in`] 按类型取回命令，
/// 不再从错误文本里扫描标记。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessFailure {
    command: String,
    detail: String,
}

impl ProcessFailure {
    /// 失败时实际执行的完整命令（不截断）。
    pub fn command(&self) -> &str {
        &self.command
    }
}

impl fmt::Display for ProcessFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "命令：{}\n{}", self.command, self.detail)
    }
}

impl std::error::Error for ProcessFailure {}

/// 从任意错误（含 anyhow 上下文链）中取回 [`ProcessFailure`]。
pub fn failure_in(error: &anyhow::Error) -> Option<&ProcessFailure> {
    error
        .chain()
        .find_map(<dyn std::error::Error>::downcast_ref::<ProcessFailure>)
}

/// 从退出码与保留的 stderr 行提取失败细节（不含命令）。
fn failure_detail(status_code: Option<i32>, stderr_lines: &[String]) -> String {
    let mut error_lines: Vec<&str> = Vec::new();

    for line in stderr_lines {
        if is_error_line(line) {
            error_lines.push(line);
        }
    }

    if !error_lines.is_empty() {
        // 只保留尾部若干行：真正的失败原因通常在最后。
        return error_lines[error_lines.len().saturating_sub(20)..].join("\n");
    }

    if !stderr_lines.is_empty() {
        return stderr_lines[stderr_lines.len().saturating_sub(20)..].join("\n");
    }

    match status_code {
        Some(code) => format!("进程以退出码 {code} 结束，且没有任何输出"),
        None => String::from("进程被信号终止，且没有任何输出"),
    }
}

/// ffmpeg 的错误行没有统一前缀，使用关键字判断。
pub fn is_error_line(line: &str) -> bool {
    let lower = line.to_lowercase();
    lower.contains("error")
        || lower.contains("invalid")
        || lower.contains("failed")
        || lower.contains("unable")
}

/// 生成可重放的命令展示串：含空白的参数加双引号，避免路径有空格时歧义。
///
/// 只加引号、不转义内部引号——目标是让用户能看懂并复制，不是构造 shell 脚本。
/// 字符串**不截断**：完整命令是成功 / 失败汇报的硬要求，排版由渲染层按模式处理。
pub fn display_command(command: &Command) -> String {
    fn quote(arg: &std::ffi::OsStr) -> String {
        let text = arg.to_string_lossy();
        if text.chars().any(char::is_whitespace) {
            format!("\"{text}\"")
        } else {
            text.into_owned()
        }
    }

    std::iter::once(quote(command.get_program()))
        .chain(command.get_args().map(quote))
        .collect::<Vec<String>>()
        .join(" ")
}

/// 执行命令，逐行回调输出；检测到取消时杀掉子进程并返回 [`Cancelled`]。
///
/// # Errors
///
/// 启动子进程失败、读取输出出错，或期间检测到取消时返回错误。
pub fn run(
    mut command: Command,
    canceller: &Canceller,
    mut on_line: impl FnMut(Stream, &str),
) -> Result<ProcessOutput> {
    canceller.check()?;

    let command_string = display_command(&command);

    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child =
        spawn_child(&mut command).with_context(|| format!("启动子进程失败：{command_string}"))?;

    let (sender, receiver) = channel::<Line>();
    let stdout_reader = spawn_line_reader(Stream::Stdout, child.stdout.take(), sender.clone());
    let stderr_reader = spawn_line_reader(Stream::Stderr, child.stderr.take(), sender.clone());
    drop(sender);

    let mut stderr_lines = Vec::new();

    loop {
        if canceller.is_cancelled() {
            return Err(cancel(&mut child, receiver, stdout_reader, stderr_reader));
        }

        match receiver.recv_timeout(POLL_INTERVAL) {
            Ok(line) => {
                on_line(line.stream, &line.text);

                if line.stream == Stream::Stderr {
                    stderr_lines.push(line.text);
                    // 诊断只需要尾部：libvmaf 的 -v info 输出可达万行，
                    // 无上限会让失败信息膨胀到不可读。分批裁剪避免每次 push 都 O(n)。
                    if stderr_lines.len() > MAX_STDERR_LINES * 2 {
                        stderr_lines.drain(..MAX_STDERR_LINES);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    if canceller.is_cancelled() {
        return Err(cancel(&mut child, receiver, stdout_reader, stderr_reader));
    }

    let status = child
        .wait()
        .with_context(|| format!("等待子进程结束失败：{command_string}"))?;

    join_quietly(stdout_reader);
    join_quietly(stderr_reader);

    Ok(ProcessOutput {
        status,
        stderr_lines,
        command: command_string,
    })
}

fn cancel(
    child: &mut Child,
    receiver: Receiver<Line>,
    stdout_reader: JoinHandle<()>,
    stderr_reader: JoinHandle<()>,
) -> anyhow::Error {
    terminate(child);
    drop(receiver);
    join_quietly(stdout_reader);
    join_quietly(stderr_reader);
    Cancelled.into()
}

fn spawn_line_reader(
    stream: Stream,
    reader: Option<impl Read + Send + 'static>,
    sender: Sender<Line>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let Some(reader) = reader else {
            return;
        };

        let mut reader = BufReader::new(reader);
        let mut buffer = Vec::with_capacity(256);
        let mut chunk = [0u8; 8 * 1024];

        loop {
            // 分块读取而不是 read_until：后者会把一整行读进缓冲，
            // 子进程写出永不换行的超长内容时内存无上限增长。
            let read = match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };

            for &byte in &chunk[..read] {
                if byte != b'\n' {
                    if buffer.len() < MAX_LINE_BYTES {
                        buffer.push(byte);
                    }
                    continue;
                }

                if !send_line(&mut buffer, stream, &sender) {
                    return;
                }
            }
        }

        // 末行可能没有换行符。
        if !buffer.is_empty() {
            let _ = send_line(&mut buffer, stream, &sender);
        }
    })
}

/// 发送一整行并清空缓冲；返回 false 表示通道已断开，调用方应停止读取。
fn send_line(buffer: &mut Vec<u8>, stream: Stream, sender: &Sender<Line>) -> bool {
    let line = String::from_utf8_lossy(buffer);
    let text = line.trim_end_matches(['\n', '\r']).to_owned();
    buffer.clear();

    sender.send(Line { stream, text }).is_ok()
}

fn terminate(child: &mut Child) {
    // 先杀整棵进程树，再回收直接子进程。
    //
    // 只 `child.kill()` 杀不掉 ffmpeg 遗留的子进程（某些 filter / 硬件解码后端）
    // 它们会继续持有 stdout/stderr 管道的写端：读线程卡在 `read_until` 上，EOF
    // 永远不来，`join_quietly` 在取消路径永久阻塞。杀树后所有写端关闭，读线程
    // 正常读到 EOF 退出，join 安全返回。
    kill_process_tree(child.id());

    let _ = child.kill();
    let _ = child.wait();
}

/// Unix 下让子进程成为新进程组组长，取消时才能终止整个进程组。
fn spawn_child(command: &mut Command) -> std::io::Result<Child> {
    cfg_select! {
        unix => {
            use std::os::unix::process::CommandExt as _;
            command.process_group(0);
            command.spawn()
        },
        _ => command.spawn(),
    }
}

fn kill_process_tree(pid: u32) {
    cfg_select! {
           windows => {
               // `/T` 杀整棵树、`/F` 强制。进程已退出时返回非零，可忽略。
               let _ = Command::new("taskkill")
                   .args(["/F", "/T", "/PID"])
                   .arg(pid.to_string())
                   .output();
           },
           unix => {
               // process_group(0) 令子进程 pgid == pid；负 pid 表示整个进程组。
               // 系统 kill 不是 Cargo 依赖，不参与本项目编译。
               let _ = Command::new("kill")
                   .arg("-KILL")
                   .arg(format!("-{pid}"))
                   .output();
           },
           _ => {
               // 其它平台由 terminate 中的 child.kill() 兜底。
           },
    }
}

fn join_quietly(handle: JoinHandle<()>) {
    let _ = handle.join();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_command_quotes_args_with_whitespace() {
        let mut command = Command::new("ffmpeg");
        command.args(["-i", "my video.mkv", "-f", "null", "-"]);
        assert_eq!(
            display_command(&command),
            "ffmpeg -i \"my video.mkv\" -f null -"
        );
    }

    #[test]
    fn display_command_keeps_full_long_paths() {
        let long_path = "a".repeat(300);
        let mut command = Command::new("ffmpeg");
        command.args(["-i", &long_path, "-f", "null", "-"]);
        let shown = display_command(&command);
        assert!(
            shown.contains(&long_path),
            "长路径必须原样保留在命令中，不得被截断"
        );
        assert!(shown.starts_with("ffmpeg -i "));
        assert!(shown.ends_with("-f null -"));
    }

    #[test]
    fn failure_detail_extracts_error_lines() {
        let lines = vec![
            "frame=1".to_owned(),
            "Error while decoding".to_owned(),
            "Conversion failed".to_owned(),
        ];
        assert_eq!(
            failure_detail(Some(1), &lines),
            "Error while decoding\nConversion failed"
        );
        assert_eq!(
            failure_detail(Some(2), &[]),
            "进程以退出码 2 结束，且没有任何输出"
        );
    }

    #[test]
    fn failure_in_recovers_command_through_context_layers() {
        let failure = ProcessFailure {
            command: "ffmpeg -i \"a.mkv\" -y out.mp4".to_owned(),
            detail: "Error while decoding".to_owned(),
        };
        let error = anyhow::Error::new(failure)
            .context("读取视频元数据失败")
            .context("压缩失败");

        let recovered = failure_in(&error).expect("上下文包装后仍应取回失败");
        assert_eq!(recovered.command(), "ffmpeg -i \"a.mkv\" -y out.mp4");
        assert_eq!(
            recovered.to_string(),
            "命令：ffmpeg -i \"a.mkv\" -y out.mp4\nError while decoding",
            "展示文案仍由 Display 生成：首行「命令：」，次行细节"
        );
        assert!(
            failure_in(&anyhow::anyhow!("读取元数据失败：无此文件")).is_none(),
            "普通错误没有结构化失败"
        );
    }

    /// 跨平台跑一段短脚本；用 `cmd`/`sh` 走真实子进程，覆盖行读取与退出码。
    fn script(script_text: &str) -> Command {
        cfg_select! {
            windows => {
                let mut command = Command::new("cmd");
                command.args(["/C", script_text]);
                command
            },
            unix => {
                let mut command = Command::new("sh");
                command.args(["-c", script_text]);
                command
            },
        }
    }

    #[test]
    fn run_reads_both_streams_and_keeps_stderr_lines() {
        let command = script("echo first & echo second 1>&2 & echo third");
        let canceller = Canceller::new();
        let mut seen = Vec::new();
        let output = run(command, &canceller, |stream, line| {
            seen.push((stream, line.to_owned()));
        })
        .expect("子进程应正常结束");

        // cmd 的 `echo x 1>&2` 会留一个尾随空格；只比较去空白后的内容。
        let seen_trimmed: Vec<(Stream, &str)> = seen
            .iter()
            .map(|(stream, text)| (*stream, text.trim()))
            .collect();
        assert!(output.success(), "脚本退出码应为 0");
        assert!(seen_trimmed.contains(&(Stream::Stdout, "first")));
        assert!(seen_trimmed.contains(&(Stream::Stdout, "third")));
        assert!(seen_trimmed.contains(&(Stream::Stderr, "second")));
        assert!(
            output
                .stderr_lines()
                .iter()
                .any(|line| line.trim() == "second"),
            "stderr 缓冲应保留错误行：{:?}",
            output.stderr_lines()
        );
        assert!(
            !output
                .stderr_lines()
                .iter()
                .any(|line| line.trim() == "first"),
            "stdout 不应混进 stderr 缓冲"
        );
    }

    #[test]
    fn run_reports_failure_with_full_command_and_error_line() {
        let command = script("echo Invalid data 1>&2 & exit /b 3");
        let canceller = Canceller::new();
        let output = run(command, &canceller, |_, _| {}).expect("子进程应启动成功");

        assert!(!output.success(), "脚本退出码应非零");
        let failure = output.failure();
        let message = failure.to_string();
        assert!(
            message.contains("命令："),
            "失败信息应带完整命令：{message}"
        );
        assert!(
            message.contains("Invalid data"),
            "失败信息应带错误行：{message}"
        );
        assert!(
            message.starts_with(&format!("命令：{}\n", failure.command())),
            "首行应为完整命令，次行起为细节：{message}"
        );
        assert!(
            message.contains("Invalid data"),
            "失败信息应带错误行：{message}"
        );
    }

    #[test]
    fn run_returns_cancelled_when_cancelled_before_spawn() {
        let canceller = Canceller::new();
        canceller.cancel();
        let error = run(script("echo should-not-run"), &canceller, |_, _| {})
            .expect_err("已取消时不应启动子进程");
        assert!(Cancelled::is_in(&error));
    }

    /// 长时间运行的子进程：直接 spawn（不带 shell），避免-grandchild 持有管道导致 join 卡住。
    fn long_running_command() -> Command {
        cfg_select! {
            windows => {
                let mut command = Command::new("ping");
                command.args(["-n", "20", "127.0.0.1"]);
                command
            },
            unix => {
                let mut command = Command::new("sleep");
                command.arg("20");
                command
            },
        }
    }

    #[test]
    fn run_terminates_child_on_cancellation() {
        use std::thread;
        use std::time::Instant;

        let canceller = Canceller::new();
        let started = Instant::now();
        let error = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(150));
                canceller.cancel();
            });
            run(long_running_command(), &canceller, |_, _| {})
        })
        .expect_err("取消应中断子进程");

        assert!(Cancelled::is_in(&error));
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "取消后应尽快返回，实际 {:?}",
            started.elapsed()
        );
    }
}
