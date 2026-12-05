//! 输出路径推导：基名、带时间戳的最终名与同批冲突去重。

use crate::format::format_unix_timestamp_compact;
use crate::path_budget::{safe_output_stem, validate_output_path};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::collections::hash_map::{Entry, RandomState};
use std::ffi::OsStr;
use std::fs;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// `final_output_path` 追加的后缀：时间戳 12 + `-` 1 + `.mp4` 4 + 冲突余量 11。
const FINAL_NAME_RESERVE: usize = 28;

/// 输出基名：`<输出目录或源目录>/<源文件名去扩展名>`。
///
/// # Errors
///
/// 源文件名不是合法 UTF-8、无法创建输出目录或取不到源目录时返回错误。
pub fn output_base_path(video: &Path, output_dir: Option<&Path>) -> Result<PathBuf> {
    let stem = video
        .file_stem()
        .and_then(|stem| stem.to_str())
        .with_context(|| format!("源文件名包含非 UTF-8 字符：{}", video.display()))?;

    let directory = match output_dir {
        Some(directory) => {
            fs::create_dir_all(directory)
                .with_context(|| format!("创建输出目录 {}", directory.display()))?;
            directory
        }
        None => video
            .parent()
            .with_context(|| format!("获取源视频所在目录：{}", video.display()))?,
    };

    // 相对路径受 MAX_PATH 260 限制，需把目录前缀计入文件名预算；
    // 绝对路径由 Rust std 自动加 `\\?\`，只受组件 255 限制。
    #[cfg(windows)]
    let directory_units = if directory.is_absolute() {
        0
    } else {
        directory
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .count()
            + 1
    };
    #[cfg(not(windows))]
    let directory_units = 0;

    let stem = safe_output_stem(stem, FINAL_NAME_RESERVE.saturating_add(directory_units))?;
    let base = directory.join(stem);
    validate_output_path(&base)?;
    Ok(base)
}

/// 最终文件名：`<基名>-<yymmddHHMMSS>.mp4`。时间戳由调用方注入，便于测试。
///
/// # Errors
///
/// 基名不是合法 UTF-8 或检查路径是否存在失败时返回错误。
pub fn final_output_path(base: &Path, unix_seconds: u64) -> Result<PathBuf> {
    let stem = base
        .file_name()
        .and_then(|stem| stem.to_str())
        .with_context(|| format!("生成输出文件名：{}", base.display()))?;

    let timestamp = format_unix_timestamp_compact(unix_seconds);
    let mut suffix = 0u32;

    loop {
        let suffix_text = if suffix == 0 {
            String::new()
        } else {
            format!("-{suffix}")
        };
        let candidate = base.with_file_name(format!("{stem}-{timestamp}{suffix_text}.mp4"));
        validate_output_path(&candidate)?;

        // 顺序批处理下够用；不防多个进程同时写同一路径的竞态。
        if !candidate
            .try_exists()
            .with_context(|| format!("检查输出文件 {} 是否存在", candidate.display()))?
        {
            return Ok(candidate);
        }

        suffix += 1;
    }
}

/// 当前 Unix 时间戳（秒）；系统时钟早于纪元时退回 0。
pub fn now_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// 同批次输出名预留器：同一个 desired 路径重复出现时追加 `-1`、`-2` 后缀。
///
/// 只解决批次内冲突，不检查磁盘上是否已存在；是否跳过已存在文件由调用方决定。
/// 典型用法：主线程先为整批预留输出路径，再分发并发任务。
///
/// 每个基名记住已分配到的最大后缀，探测从上次的位置继续：整批预留是 O(N)，
/// 而逐个从 `-1` 重扫在 N 个同名文件时会退化成 O(N²) 次哈希与路径拼接。
#[derive(Debug, Default)]
pub struct OutputNames<H: BuildHasher = RandomState> {
    next_suffix: HashMap<PathBuf, u32, H>,
}

impl OutputNames<RandomState> {
    /// 使用默认哈希器构造空的预留器。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl<H: BuildHasher> OutputNames<H> {
    /// 使用指定哈希器构造；测试用计数哈希器把探测次数变成可断言的事实。
    #[must_use]
    pub fn with_hasher(hasher: H) -> Self {
        Self {
            next_suffix: HashMap::with_hasher(hasher),
        }
    }

    /// 预留 `desired`；已被占用时返回追加了最小可用后缀的名字。
    #[must_use]
    pub fn reserve(&mut self, desired: &Path) -> PathBuf {
        let key = desired.to_path_buf();

        let last_suffix = match self.next_suffix.entry(key.clone()) {
            Entry::Vacant(entry) => {
                entry.insert(0);
                return key;
            }
            Entry::Occupied(entry) => *entry.get(),
        };

        let mut suffix = last_suffix;
        loop {
            suffix += 1;
            let candidate = suffixed(desired, suffix);

            // 候选名可能已被别的文件当作 desired 占用（如 photo-1.webp 先到），
            // 此时必须跳过，不能覆盖。
            let vacant = match self.next_suffix.entry(candidate.clone()) {
                Entry::Occupied(_) => false,
                Entry::Vacant(entry) => {
                    entry.insert(0);
                    true
                }
            };
            if vacant {
                self.next_suffix.insert(key, suffix);
                return candidate;
            }
        }
    }
}

/// 按 `stem-suffix.ext` 生成候选名；无扩展名时不追加尾点。
fn suffixed(desired: &Path, suffix: u32) -> PathBuf {
    let stem = desired.file_stem().unwrap_or(OsStr::new(""));
    let extension = desired.extension().unwrap_or(OsStr::new(""));

    if extension.is_empty() {
        desired.with_file_name(format!("{}-{suffix}", stem.display()))
    } else {
        desired.with_file_name(format!(
            "{}-{suffix}.{}",
            stem.display(),
            extension.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path_budget::MAX_COMPONENT_UTF16;

    #[derive(Debug)]
    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(".tmp-tests")
                .join(format!("media-box-outpath-{label}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl std::ops::Deref for TestDir {
        type Target = Path;

        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn batch_reservation_keeps_first_and_suffixes_rest() {
        let mut names = OutputNames::new();
        let desired = Path::new("out/photo.webp");

        assert_eq!(names.reserve(desired), *desired);
        assert_eq!(names.reserve(desired), PathBuf::from("out/photo-1.webp"));
        assert_eq!(names.reserve(desired), PathBuf::from("out/photo-2.webp"));
    }

    #[test]
    fn batch_reservation_handles_extensionless_names() {
        let mut names = OutputNames::new();
        let desired = Path::new("out/movie");

        assert_eq!(names.reserve(desired), *desired);
        assert_eq!(names.reserve(desired), PathBuf::from("out/movie-1"));
    }

    #[test]
    fn batch_reservation_skips_names_reserved_by_other_files() {
        // 先有文件就叫 photo-1.webp，同名 photo.webp 后到时必须跳过它。
        let mut names = OutputNames::new();

        assert_eq!(
            names.reserve(Path::new("out/photo-1.webp")),
            PathBuf::from("out/photo-1.webp")
        );
        assert_eq!(
            names.reserve(Path::new("out/photo.webp")),
            PathBuf::from("out/photo.webp")
        );
        assert_eq!(
            names.reserve(Path::new("out/photo.webp")),
            PathBuf::from("out/photo-2.webp")
        );
    }

    #[test]
    fn final_name_uses_injected_timestamp() {
        let output = final_output_path(Path::new("out/movie"), 0).unwrap();
        assert_eq!(output, PathBuf::from("out/movie-700101000000.mp4"));
    }

    #[test]
    fn long_source_stem_is_truncated_within_final_name_budget() {
        // Windows 相对路径受 MAX_PATH 260 限制，这里用短相对路径避免绝对路径
        // 触发扩展长度路径预算；output_base_path 只在该 crate 根下建目录。
        let dir = TestDir::new("stem");
        let name = format!("{}.mkv", "a".repeat(300));
        let base = output_base_path(Path::new(&name), Some(&dir)).unwrap();
        let final_name = final_output_path(&base, 0).unwrap();
        let file_name = final_name.file_name().unwrap().to_string_lossy();
        assert!(
            file_name.encode_utf16().count() <= MAX_COMPONENT_UTF16,
            "最终输出名不能超组件上限：{file_name}"
        );
        assert!(file_name.ends_with("-700101000000.mp4"));
    }

    #[test]
    fn colliding_names_get_increasing_suffixes() {
        // 副作用收敛在项目内（crate 根下的临时目录）：系统临时目录在
        // DSH 工作区之外，工作区策略下创建目录会被沙箱拒绝。
        let dir = TestDir::new("collide");

        let first = final_output_path(&dir.join("movie"), 0).unwrap();
        fs::write(&first, b"x").unwrap();

        let second = final_output_path(&dir.join("movie"), 0).unwrap();

        assert_ne!(first, second, "同一时间戳不得返回已存在的路径");
        assert!(
            second
                .file_name()
                .unwrap()
                .to_string_lossy()
                .contains("-1.mp4")
        );
    }
}
