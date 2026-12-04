//! 进程专属临时目录：CRF 搜索期样本的统一落点。
//!
//! 目录名带 pid，多个进程互不干扰；正常退出由 `SampleCache::drop` 逐文件清理，
//! 强退（`process::exit`）时由 Ctrl+C handler 调用 [`cleanup`] 整目录清除。

use std::path::{Path, PathBuf};

/// 当前进程的临时样本目录。
pub(crate) fn dir() -> PathBuf {
    std::env::temp_dir().join(format!("media-box-{}", std::process::id()))
}

/// 清理当前进程的临时样本目录。
pub(crate) fn cleanup() {
    cleanup_dir(&dir());
}

/// 生成样本临时路径：`sample_s<序号>c<CRF>_<源标识>.mp4`。
///
/// 源标识由 `source` 路径的 FNV-1a 哈希给出，避免同进程并发处理多个视频时
/// 同名 `(crf, index)` 样本互相覆盖；容器固定 mp4，与源扩展名无关。
pub(crate) fn sample_path(source: &Path, crf: f64, index: usize) -> PathBuf {
    let name = format!(
        "sample_s{sample}c{crf:.2}_{tag:016x}.mp4",
        sample = index + 1,
        tag = source_tag(source),
    );
    dir().join(name)
}

/// 路径的 FNV-1a 哈希，只用于文件名区分，不参与安全判断。
fn source_tag(path: &Path) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    let mut hash = OFFSET;
    // 用原生字节而非 to_string_lossy：后者会把不同的非 UTF-8 路径折叠成同一个
    // U+FFFD 串，导致源区分失效；文件名虽要求 UTF-8，父目录并不要求。
    for byte in path.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// 清理给定目录下的全部内容；删除失败时尽最大努力，不向调用方传播错误。
pub(crate) fn cleanup_dir(dir: &Path) {
    // 强退路径不能因为某个文件被占用或目录只读而中止；remove_dir_all 在中途
    // 失败时可能已删掉部分条目，剩余条目留给下次运行，不影响进程退出。
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn sample_path_uses_mp4_and_distinguishes_sources() {
        let dotted = Path::new("out/这是.示例文件");
        let plain = Path::new("out/示例文件");
        let first = sample_path(dotted, 20.0, 0);
        let second = sample_path(plain, 20.0, 0);

        assert_eq!(first.extension().and_then(|e| e.to_str()), Some("mp4"));
        assert_ne!(first.file_name(), second.file_name());
        assert_ne!(source_tag(dotted), source_tag(plain));
    }

    #[cfg(windows)]
    #[test]
    fn source_tag_distinguishes_non_utf8_paths() {
        use std::ffi::{OsStr, OsString};
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        // 两个不同的未配对代理项：to_string_lossy 都会变成 U+FFFD，
        // 但原生字节不同，源标识必须把它们区分开。
        let make = |tail: u16| {
            let mut wide: Vec<u16> = OsStr::new("out\\movie").encode_wide().collect();
            wide.push(tail);
            PathBuf::from(OsString::from_wide(&wide))
        };
        let left = make(0xD800);
        let right = make(0xD801);

        assert_ne!(
            source_tag(&left),
            source_tag(&right),
            "不同非 UTF-8 路径不能折叠成同一源标识"
        );
    }

    #[test]
    fn cleanup_dir_removes_samples_and_directory() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp-tests")
            .join(format!("temp-files-cleanup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("sample_s1c20.00.mp4"), b"a").unwrap();
        fs::write(dir.join("sample_s2c20.00.mp4"), b"b").unwrap();

        cleanup_dir(&dir);

        assert!(!dir.exists(), "整目录应被清除，包括其中所有样本");
    }
}
