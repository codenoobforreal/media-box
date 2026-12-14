//! 仓库自检：文档契约与结构契约。单文件，只用标准库，由 `gate.sh` 用 rustc 现编现跑。
//!
//! ```text
//! rustc --edition 2024 -O scripts/check.rs -o <bin>
//! <bin> docs      # 路径可解析、篇幅预算、guard 可解析、规则不重复
//! <bin> shapes    # 依赖形状、bench 配置、测试禁外部二进制
//! ```
//!
//! 为什么不做成 workspace 成员（xtask）：为了两个检查器在 `Cargo.toml` 里多一个
//! crate、多一条 Cargo.lock 记录，不划算；这里一个文件、零依赖，改起来不用碰
//! 构建拓扑。代价是它不受 `cargo clippy` 管，`gate.sh` 用 `rustfmt --check` 兜住格式。
//!
//! 工作目录即仓库根（`gate.sh` 先 cd 到根），也可用 `REPO_ROOT` 覆盖。
//! 不按 `cargo metadata` 判 bench 的 `harness`：metadata 的 target 不含该字段，
//! 只能读各 crate 的 `[[bench]]` 声明。

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// 常驻文档的行数上限：每次会话都要读，必须有预算。
const AGENTS_BUDGET: usize = 140;
/// 按需文档的行数上限。
const DOC_BUDGET: usize = 220;
/// 判重的最短正文长度：中文一句 40 字已相当于英文 100+ 字符。
const DUPLICATE_MIN_CHARS: usize = 40;
/// 参与路径检查的扩展名。
const PATH_EXTS: [&str; 6] = ["rs", "md", "toml", "jsonc", "txt", "sh"];

fn main() -> ExitCode {
    let root = repo_root();
    if !root.join("AGENTS.md").is_file() {
        say("请在仓库根运行（或设 REPO_ROOT 指向仓库根）");
        return ExitCode::from(2);
    }
    match std::env::args().nth(1).as_deref() {
        Some("docs") => finish("文档检查", &run_docs(&root)),
        Some("shapes") => finish("结构契约检查", &run_shapes(&root)),
        _ => {
            say("用法：check docs | check shapes");
            ExitCode::from(2)
        }
    }
}

fn finish(label: &str, fails: &[String]) -> ExitCode {
    for message in fails {
        say(&format!("!! {message}"));
    }
    if fails.is_empty() {
        say(&format!("{label}通过"));
        return ExitCode::SUCCESS;
    }
    say(&format!("\n{label}失败 {} 项", fails.len()));
    ExitCode::FAILURE
}

fn say(message: &str) {
    let _ = writeln!(std::io::stderr(), "{message}");
}

fn repo_root() -> PathBuf {
    if let Some(root) = std::env::var_os("REPO_ROOT") {
        return PathBuf::from(root);
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

// ---------------------------------------------------------------- docs

fn run_docs(root: &Path) -> Vec<String> {
    let mut docs = vec![root.join("AGENTS.md")];
    docs.extend(rs_files_of(&root.join("docs").join("agent"), "md"));
    docs.retain(|path| path.is_file());
    if docs.is_empty() {
        return vec!["没有找到 AGENTS.md".to_string()];
    }

    let mut fails = Vec::new();
    let mut texts = Vec::new();
    for path in &docs {
        let Ok(text) = fs::read_to_string(path) else {
            fails.push(format!("读不了 {}", rel(root, path)));
            continue;
        };
        fails.extend(check_paths(root, path, &text));
        fails.extend(check_budget(root, path, &text));
        fails.extend(check_guards(root, path, &text));
        texts.push((rel(root, path), text));
    }
    fails.extend(check_duplicates(&texts));
    fails
}

fn check_paths(root: &Path, owner: &Path, text: &str) -> Vec<String> {
    let mut fails = Vec::new();
    for span in backticked(text) {
        // 只检查带目录的路径；裸 `vmaf.rs` 是模块名，不是可解析路径。
        if !span.contains('/')
            || span.contains("..")
            || span.contains(['*', '{', '}', '<', '>'])
            || !PATH_EXTS
                .iter()
                .any(|ext| span.ends_with(&format!(".{ext}")))
        {
            continue;
        }
        if resolve(root, owner, span).is_none() {
            fails.push(format!("{}: 路径不存在 `{span}`", rel(root, owner)));
        }
    }
    fails
}

fn check_budget(root: &Path, path: &Path, text: &str) -> Vec<String> {
    let limit = if path.ends_with("AGENTS.md") {
        AGENTS_BUDGET
    } else {
        DOC_BUDGET
    };
    let total = text.lines().count();
    if total <= limit {
        return Vec::new();
    }
    vec![format!(
        "{}: {total} 行，超出预算 {limit} 行（新增须先删等量旧行）",
        rel(root, path)
    )]
}

fn check_guards(root: &Path, owner: &Path, text: &str) -> Vec<String> {
    const MARKER: &str = "<!-- guard:";
    let mut fails = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(MARKER) {
        let after = &rest[start + MARKER.len()..];
        let Some(end) = after.find("-->") else { break };
        let body = after[..end].trim();
        rest = &after[end + 3..];
        let Some((target, function)) = body.rsplit_once("::") else {
            fails.push(format!(
                "{}: guard 标记缺少 `::函数名`：{body}",
                rel(root, owner)
            ));
            continue;
        };
        let target = target.trim();
        let function = function.trim();

        match resolve(root, owner, target) {
            None => fails.push(format!(
                "{}: guard 指向的文件不存在 `{target}`",
                rel(root, owner)
            )),
            Some(source) => {
                let Ok(code) = fs::read_to_string(&source) else {
                    fails.push(format!(
                        "{}: guard 指向的文件读不了 `{target}`",
                        rel(root, owner)
                    ));
                    continue;
                };
                if !defines_fn(&code, function) {
                    fails.push(format!(
                        "{}: guard 指向的测试不存在 `{target}::{function}`",
                        rel(root, owner)
                    ));
                }
            }
        }
    }
    fails
}

/// 同一句正文出现在多个文件里就是双源：改一处漏一处必然漂移。
fn check_duplicates(texts: &[(String, String)]) -> Vec<String> {
    let mut owners: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, text) in texts {
        for line in prose_lines(text) {
            let stripped = strip_list_marker(&line);
            if stripped.chars().count() < DUPLICATE_MIN_CHARS
                || stripped.starts_with('#')
                || stripped.starts_with("<!--")
            {
                continue;
            }
            let key: String = stripped.chars().filter(|ch| !ch.is_whitespace()).collect();
            owners.entry(key).or_default().push(name.clone());
        }
    }

    owners
        .into_iter()
        .filter(|(_, files)| files.len() > 1)
        .map(|(line, files)| {
            let head: String = line.chars().take(40).collect();
            format!("同一段文字出现在 {files:?}：{head}…（规则只陈述一次）")
        })
        .collect()
}

/// 去掉代码块与表格后的正文行：预算与判重都只看正文。
fn prose_lines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_fence = false;
    for raw in text.lines() {
        let trimmed = raw.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.starts_with('|') {
            continue;
        }
        out.push(raw.trim().to_string());
    }
    out
}

fn strip_list_marker(line: &str) -> &str {
    let trimmed = line.trim_start();
    let without_marker = if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))
        .or_else(|| trimmed.strip_prefix("> "))
    {
        rest
    } else {
        // `1. ` / `12. ` 这类有序列表
        let digits: String = trimmed.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            trimmed
        } else {
            trimmed[digits.len()..]
                .strip_prefix(". ")
                .unwrap_or(trimmed)
                .trim_start()
        }
    };
    without_marker.trim()
}

// -------------------------------------------------------------- shapes

fn run_shapes(root: &Path) -> Vec<String> {
    let mut fails = check_core_has_no_clap(root);
    fails.extend(check_bench_harness(root));
    fails.extend(check_no_external_binaries(root));
    fails
}

/// core 的 normal + build 依赖不得含 clap。
///
/// 必须排除 dev-dependencies：`cargo tree -p media-box-core` 的裸输出**会**
/// 显示 clap，来源是 `criterion -> hotpath -> clap`，裸检查会假阳性。
fn check_core_has_no_clap(root: &Path) -> Vec<String> {
    let output = Command::new("cargo")
        .args([
            "tree",
            "-p",
            "media-box-core",
            "-e",
            "normal,build",
            "--prefix",
            "none",
        ])
        .current_dir(root)
        .output();

    let output = match output {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            let first = String::from_utf8_lossy(&output.stderr)
                .lines()
                .next()
                .unwrap_or("")
                .to_string();
            return vec![format!("cargo tree 执行失败：{first}")];
        }
        Err(error) => return vec![format!("无法执行 cargo：{error}")],
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let offenders: Vec<&str> = stdout
        .lines()
        .filter(|line| line.starts_with("clap v"))
        .collect();
    if offenders.is_empty() {
        return Vec::new();
    }
    vec![format!(
        "media-box-core 的 normal/build 依赖里出现 clap：{}",
        offenders.join("；")
    )]
}

/// 每个 bench 都要 `harness = false`，且 `benches/*.rs` 与 `[[bench]]` 一一对应。
fn check_bench_harness(root: &Path) -> Vec<String> {
    let mut fails = Vec::new();
    let mut declared_total = 0;

    for manifest in crate_manifests(root) {
        let Ok(text) = fs::read_to_string(&manifest) else {
            continue;
        };
        let crate_name = manifest
            .parent()
            .and_then(Path::file_name)
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let decls = bench_decls(&text);
        declared_total += decls.len();

        for decl in &decls {
            if !decl.harness_off {
                let name = decl.name.as_deref().unwrap_or("<无名>");
                fails.push(format!(
                    "{crate_name} 的 bench `{name}` 必须声明 harness = false"
                ));
            }
        }

        let declared: Vec<&str> = decls
            .iter()
            .filter_map(|decl| decl.name.as_deref())
            .collect();
        let benches_dir = manifest
            .parent()
            .map_or_else(PathBuf::new, |dir| dir.join("benches"));
        for source in rs_files_of(&benches_dir, "rs") {
            let stem = source
                .file_stem()
                .map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
            if !declared.contains(&stem.as_str()) {
                fails.push(format!(
                    "{} 没有对应的 [[bench]] 声明（会退化成 libtest，cargo bench 静默跑 0 个基准）",
                    rel(root, &source)
                ));
            }
        }
    }

    if declared_total == 0 {
        fails.push("没有任何 [[bench]] 声明：Criterion 基准已失效".to_string());
    }
    fails
}

struct BenchDecl {
    name: Option<String>,
    harness_off: bool,
}

/// 读 `[[bench]]` 段。Cargo 的 TOML 在这里形状固定，手写扫描比引入 toml 依赖划算。
fn bench_decls(text: &str) -> Vec<BenchDecl> {
    let mut out: Vec<BenchDecl> = Vec::new();
    let mut current: Option<BenchDecl> = None;

    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line == "[[bench]]" {
            out.extend(current.take());
            current = Some(BenchDecl {
                name: None,
                harness_off: false,
            });
            continue;
        }
        if line.starts_with('[') {
            out.extend(current.take());
            continue;
        }
        let Some(decl) = current.as_mut() else {
            continue;
        };
        if let Some(value) = line
            .strip_prefix("name")
            .and_then(|rest| rest.split('=').nth(1))
        {
            decl.name = Some(value.trim().trim_matches('"').to_string());
        } else if line.starts_with("harness") {
            decl.harness_off = line
                .split('=')
                .nth(1)
                .is_some_and(|value| value.trim() == "false");
        }
    }
    out.extend(current);
    out
}

/// `tests/` 与 `benches/` 不得起 ffmpeg / ffprobe。
///
/// 不是禁「所有子进程」：`tests/cli.rs` 与 `tests/e2e.rs` 本来就要驱动本地
/// 编译产物（`CARGO_BIN_EXE_*`），禁的是外部二进制与素材。
fn check_no_external_binaries(root: &Path) -> Vec<String> {
    const FORBIDDEN: [&str; 4] = ["\"ffmpeg\"", "\"ffprobe\"", "'ffmpeg'", "'ffprobe'"];
    let mut fails = Vec::new();
    for krate in crate_dirs(root) {
        for kind in ["tests", "benches"] {
            for file in rs_files_of(&krate.join(kind), "rs") {
                let Ok(text) = fs::read_to_string(&file) else {
                    continue;
                };
                for token in FORBIDDEN {
                    if text.contains(token) {
                        fails.push(format!(
                            "{} 出现 {token}：测试不得起外部二进制",
                            rel(root, &file)
                        ));
                    }
                }
            }
        }
    }
    fails
}

// ------------------------------------------------------------- helpers

/// 解析一个引用：仓库根 → 所属文档目录 → `crates/*` → `ffmpeg_examples`。
///
/// 文档里 `tests/performance.rs` 这类写法是「相对 crate 根」的简写，
/// 只按仓库根解析会把合法引用判成悬空。
fn resolve(root: &Path, owner: &Path, span: &str) -> Option<PathBuf> {
    let mut candidates = vec![root.join(span), root.join("ffmpeg_examples").join(span)];
    if let Some(dir) = owner.parent() {
        candidates.push(dir.join(span));
    }
    candidates.extend(crate_dirs(root).into_iter().map(|dir| dir.join(span)));
    candidates.into_iter().find(|path| path.exists())
}

fn defines_fn(text: &str, function: &str) -> bool {
    let needle = format!("fn {function}");
    text.match_indices(&needle).any(|(index, _)| {
        text[index + needle.len()..]
            .chars()
            .next()
            .is_none_or(|ch| !(ch.is_alphanumeric() || ch == '_'))
    })
}

/// 取出文内所有反引号片段。未闭合的反引号之后的内容不再计入。
fn backticked(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else { break };
        out.push(&after[..end]);
        rest = &after[end + 1..];
    }
    out
}

fn crate_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs = dirs_in(&root.join("crates"));
    dirs.sort();
    dirs
}

fn crate_manifests(root: &Path) -> Vec<PathBuf> {
    crate_dirs(root)
        .into_iter()
        .map(|dir| dir.join("Cargo.toml"))
        .filter(|manifest| manifest.is_file())
        .collect()
}

fn dirs_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

/// 递归收集指定扩展名的文件，结果排序保证报告稳定。
fn rs_files_of(dir: &Path, extension: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect(dir, extension, &mut out);
    out.sort();
    out
}

fn collect(dir: &Path, extension: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, extension, out);
        } else if path.extension().is_some_and(|ext| ext == extension) {
            out.push(path);
        }
    }
}

fn rel(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}
