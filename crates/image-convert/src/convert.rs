use crate::codecs;
use crate::format::{Encoder, TargetFormat, image_extensions};
use crate::metadata::{Metadata, MetadataMode};
use crate::output_path::output_path;
use anyhow::{Context, Result};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::codecs::webp::WebPEncoder;
use image::{ColorType, DynamicImage, ExtendedColorType, GenericImageView, ImageEncoder};
use media_box_core::media_scan::{ScannedFile, collect_files};
use media_box_core::output_path::OutputNames;
use std::any::Any;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

/// 批量转换选项。
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ConvertOptions {
    pub inputs: Vec<PathBuf>,
    pub output_dir: Option<PathBuf>,
    pub format: TargetFormat,
    pub quality: u8,
    pub depth: u8,
    pub jobs: usize,
    pub overwrite: bool,
    pub dry_run: bool,
    /// PNG 输出时启用最高压缩（无损）。
    pub optimize: bool,
    /// 源图片元数据的处理方式。
    pub metadata: MetadataMode,
}

/// 单个文件的转换结果。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ConvertOutcome {
    /// 转换成功并已落盘。
    Success {
        source: PathBuf,
        target: PathBuf,
        bytes: u64,
    },
    /// 目标已存在且未开启覆盖，跳过。
    Skipped { source: PathBuf, target: PathBuf },
    /// --dry-run 下计划转换，未写盘。
    Planned { source: PathBuf, target: PathBuf },
    /// 转换失败，附带错误首条信息。
    Failed {
        source: PathBuf,
        target: PathBuf,
        error: String,
    },
}

impl ConvertOutcome {
    pub(crate) fn source(&self) -> &Path {
        match self {
            Self::Success { source, .. }
            | Self::Skipped { source, .. }
            | Self::Planned { source, .. }
            | Self::Failed { source, .. } => source,
        }
    }

    pub(crate) fn target(&self) -> &Path {
        match self {
            Self::Success { target, .. }
            | Self::Skipped { target, .. }
            | Self::Planned { target, .. }
            | Self::Failed { target, .. } => target,
        }
    }
}

/// 收集所有起始路径下的图片。
///
/// - 显式传入的文件一律接受（由调用方负责其可解码性）；
/// - 目录内容按图片扩展名筛选，depth 为递归层级，0 表示只看当前目录；
/// - 符号链接跳过，重复路径去重。
fn collect_images(inputs: &[impl AsRef<Path>], depth: u8) -> Result<Vec<ScannedFile>> {
    collect_files(inputs, &image_extensions(), Some(depth))
}

/// 运行批量转换，返回逐文件结果（按源路径排序，保证输出稳定）。
pub(crate) fn run(options: &ConvertOptions) -> Result<Vec<ConvertOutcome>> {
    if !options.format.can_write() {
        anyhow::bail!("目标格式 {} 不能作为输出", options.format.extension());
    }

    let images = collect_images(&options.inputs, options.depth)?;
    if images.is_empty() {
        return Ok(Vec::new());
    }

    let extension = options.format.extension();

    if options.dry_run {
        return Ok(plan_dry_run(&images, options, extension));
    }

    Ok(run_tasks(&plan_tasks(&images, options, extension), options))
}

/// 为 --meta list 收集输入并打印每个源图片的元数据摘要，不执行转换。
pub(crate) fn list_metadata(
    options: &ConvertOptions,
    writer: &mut impl std::io::Write,
) -> Result<()> {
    let images = collect_images(&options.inputs, options.depth)?;
    if images.is_empty() {
        anyhow::bail!("未找到任何图片");
    }

    for image in images {
        match crate::metadata::read_metadata(&image.path) {
            Ok(metadata) => writeln!(writer, "{}", describe(&image.path, &metadata))?,
            Err(error) => writeln!(writer, "失败 {}：{error:#}", image.path.display())?,
        }
    }
    Ok(())
}

/// 生成单张源图片的元数据摘要文本。
fn describe(source: &Path, metadata: &Metadata) -> String {
    match (&metadata.exif, &metadata.icc) {
        (Some(exif), Some(icc)) => format!(
            "{}：EXIF {} 字节，ICC {} 字节",
            source.display(),
            exif.len(),
            icc.len()
        ),
        (Some(exif), None) => {
            format!("{}：EXIF {} 字节，无 ICC", source.display(), exif.len())
        }
        (None, Some(icc)) => {
            format!("{}：无 EXIF，ICC {} 字节", source.display(), icc.len())
        }
        (None, None) => format!("{}：无元数据", source.display()),
    }
}

/// 为 --dry-run 生成计划结果，不写盘。
///
/// 必须与 [`plan_tasks`] 走同一套输出名预留：同名源在计划里就要拿到 `-1` 后缀，
/// 否则用户按计划核对时会以为两条源会写到同一个文件。
fn plan_dry_run(
    images: &[ScannedFile],
    options: &ConvertOptions,
    extension: &str,
) -> Vec<ConvertOutcome> {
    let mut names = OutputNames::new();
    images
        .iter()
        .map(|image| match resolve_target(image, options, extension) {
            Ok(target) => ConvertOutcome::Planned {
                source: image.path.clone(),
                target: names.reserve(&target),
            },
            Err(error) => ConvertOutcome::Failed {
                source: image.path.clone(),
                target: PathBuf::new(),
                error: error.to_string(),
            },
        })
        .collect()
}

/// 为整批预留输出路径，保证同批同名文件互不覆盖。
fn plan_tasks(images: &[ScannedFile], options: &ConvertOptions, extension: &str) -> Vec<Task> {
    let mut names = OutputNames::new();
    let mut tasks = Vec::with_capacity(images.len());
    for image in images {
        match resolve_target(image, options, extension) {
            Ok(target) => tasks.push(Task::Convert {
                source: image.path.clone(),
                target: names.reserve(&target),
            }),
            Err(error) => tasks.push(Task::Failed {
                source: image.path.clone(),
                error: error.to_string(),
            }),
        }
    }
    tasks
}

/// 用工作池并发执行任务，收集并按源路径排序结果。
fn run_tasks(tasks: &[Task], options: &ConvertOptions) -> Vec<ConvertOutcome> {
    let (task_tx, task_rx) = mpsc::channel::<usize>();
    let (result_tx, result_rx) = mpsc::channel::<ConvertOutcome>();
    let task_rx = Arc::new(Mutex::new(task_rx));

    let workers = options.jobs.max(1).min(tasks.len().max(1));
    thread::scope(|scope| {
        for _ in 0..workers {
            let task_rx = Arc::clone(&task_rx);
            let result_tx = result_tx.clone();
            scope.spawn(move || {
                loop {
                    let index = {
                        let receiver = task_rx.lock().expect("任务队列锁中毒");
                        match receiver.recv() {
                            Ok(index) => index,
                            Err(mpsc::RecvError) => return,
                        }
                    };
                    // image 的解码器对畸形输入存在 panic 路径；单文件 panic 只算该文件
                    // 失败，不能中断整批（panic 仍由默认钩子打印到 stderr 便于定位）。
                    let outcome =
                        catch_unwind(AssertUnwindSafe(|| convert_task(index, tasks, options)))
                            .unwrap_or_else(|payload| failed_after_panic(index, tasks, &*payload));
                    if result_tx.send(outcome).is_err() {
                        return;
                    }
                }
            });
        }

        for (index, _) in tasks.iter().enumerate() {
            let _ = task_tx.send(index);
        }
        drop(task_tx);
    });
    drop(result_tx);

    let mut outcomes: Vec<ConvertOutcome> = result_rx.into_iter().collect();
    outcomes.sort_by(|left, right| left.source().cmp(right.source()));
    outcomes
}

/// 一个待处理任务：路径已解析并预留，或已确定失败。
enum Task {
    Convert { source: PathBuf, target: PathBuf },
    Failed { source: PathBuf, error: String },
}

/// 任务内 panic 的兜底结果：保留源/目标信息，错误文本取自 panic 消息。
fn failed_after_panic(index: usize, tasks: &[Task], payload: &(dyn Any + Send)) -> ConvertOutcome {
    let (source, target) = match &tasks[index] {
        Task::Convert { source, target } => (source.clone(), target.clone()),
        Task::Failed { source, .. } => (source.clone(), PathBuf::new()),
    };
    let message = payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| String::from("未知 panic"));

    ConvertOutcome::Failed {
        source,
        target,
        error: format!("内部错误（panic）：{message}"),
    }
}

fn convert_task(index: usize, tasks: &[Task], options: &ConvertOptions) -> ConvertOutcome {
    match &tasks[index] {
        Task::Failed { source, error } => ConvertOutcome::Failed {
            source: source.clone(),
            target: PathBuf::new(),
            error: error.clone(),
        },
        Task::Convert { source, target } => {
            if !options.overwrite && target.exists() {
                return ConvertOutcome::Skipped {
                    source: source.clone(),
                    target: target.clone(),
                };
            }

            match convert_one(source, target, options) {
                Ok(bytes) => ConvertOutcome::Success {
                    source: source.clone(),
                    target: target.clone(),
                    bytes,
                },
                Err(error) => ConvertOutcome::Failed {
                    source: source.clone(),
                    target: target.clone(),
                    error: format!("{error:#}"),
                },
            }
        }
    }
}

fn resolve_target(
    source: &ScannedFile,
    options: &ConvertOptions,
    extension: &str,
) -> std::result::Result<PathBuf, crate::output_path::OutputPathError> {
    output_path(
        &source.path,
        options.output_dir.as_deref(),
        &source.root,
        extension,
    )
}

/// 解码并编码单个文件，原子写盘，返回输出字节数。
fn convert_one(source: &Path, target: &Path, options: &ConvertOptions) -> Result<u64> {
    let image = codecs::decode_input(source)?;

    // keep 模式尽力读取源元数据：读不到按无元数据处理，但不能静默——
    // 用户分不清「源本来没有元数据」和「读取失败被丢掉」。
    let metadata = if options.metadata == MetadataMode::Keep {
        match crate::metadata::read_metadata(source) {
            Ok(metadata) => metadata,
            Err(error) => {
                warn_metadata_read_failure(source, &error);
                Metadata::default()
            }
        }
    } else {
        Metadata::default()
    };

    let buffer = encode_to_buffer(
        &image,
        options.format,
        options.quality,
        options.optimize,
        &metadata,
    )
    .with_context(|| format!("编码图片 {}", source.display()))?;

    write_atomic(target, &buffer).with_context(|| format!("写入输出 {}", target.display()))
}

#[expect(
    clippy::print_stderr,
    reason = "CLI 工具：元数据读取失败只告警，不能中断整批转换"
)]
fn warn_metadata_read_failure(source: &Path, error: &anyhow::Error) {
    eprintln!(
        "警告：{} 的元数据读取失败，按无元数据处理：{error:#}",
        source.display()
    );
}

/// 把动态图像编码为内存字节。
///
/// JPEG 使用可配置质量的编码器；PNG 在 optimize 时启用最高压缩，
/// 并在 keep 模式透传 EXIF/ICC；WebP 用无损编码并透传元数据；其余格式走通用写出。
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "编码选项一一对应 CLI 开关，拆成枚举反而要在调用点重新组装"
)]
fn encode_to_buffer(
    image: &DynamicImage,
    format: TargetFormat,
    quality: u8,
    optimize: bool,
    metadata: &Metadata,
) -> Result<Vec<u8>> {
    let mut cursor = std::io::Cursor::new(Vec::<u8>::new());
    match format.encoder() {
        Encoder::Jpeg => {
            // JPEG 不支持 alpha：encode_image 经 DynamicImage 的 Rgba8 视图降为 RGB，
            // 直接丢弃 alpha（不合成背景），这是既定行为。
            let mut encoder = JpegEncoder::new_with_quality(&mut cursor, quality);
            apply_metadata(&mut encoder, metadata);
            encoder.encode_image(image)?;
        }
        Encoder::Png => {
            let (width, height) = image.dimensions();
            let (color, data) = pixel_buffer(image);
            let compression = if optimize {
                CompressionType::Best
            } else {
                CompressionType::Fast
            };
            let mut encoder =
                PngEncoder::new_with_quality(&mut cursor, compression, FilterType::Adaptive);
            apply_metadata(&mut encoder, metadata);
            encoder.write_image(&data, width, height, color)?;
        }
        Encoder::WebP => {
            let (width, height) = image.dimensions();
            let (color, data) = webp_pixel_buffer(image);
            let mut encoder = WebPEncoder::new_lossless(&mut cursor);
            apply_metadata(&mut encoder, metadata);
            encoder.write_image(&data, width, height, color)?;
        }
        Encoder::Generic => {
            let TargetFormat::Standard(format) = format;
            image.write_to(&mut cursor, format)?;
        }
    }
    Ok(cursor.into_inner())
}

/// 尽力把 EXIF / ICC 写进编码器；编码器不支持时静默跳过，不阻断转换。
fn apply_metadata(encoder: &mut impl ImageEncoder, metadata: &Metadata) {
    if let Some(exif) = &metadata.exif {
        let _ = encoder.set_exif_metadata(exif.clone());
    }
    if let Some(icc) = &metadata.icc {
        let _ = encoder.set_icc_profile(icc.clone());
    }
}

/// 取图像用于编码的（颜色类型，原始像素字节），保留原始位深与通道。
fn pixel_buffer(image: &DynamicImage) -> (ExtendedColorType, Vec<u8>) {
    match image.color() {
        ColorType::L8 => (ExtendedColorType::L8, image.to_luma8().as_raw().clone()),
        ColorType::La8 => (
            ExtendedColorType::La8,
            image.to_luma_alpha8().as_raw().clone(),
        ),
        ColorType::Rgb8 => (ExtendedColorType::Rgb8, image.to_rgb8().as_raw().clone()),
        ColorType::Rgba8 => (ExtendedColorType::Rgba8, image.to_rgba8().as_raw().clone()),
        ColorType::L16 => (
            ExtendedColorType::L16,
            u16_native_bytes(image.to_luma16().as_raw()),
        ),
        ColorType::La16 => (
            ExtendedColorType::La16,
            u16_native_bytes(image.to_luma_alpha16().as_raw()),
        ),
        ColorType::Rgb16 => (
            ExtendedColorType::Rgb16,
            u16_native_bytes(image.to_rgb16().as_raw()),
        ),
        ColorType::Rgba16 => (
            ExtendedColorType::Rgba16,
            u16_native_bytes(image.to_rgba16().as_raw()),
        ),
        other if other.has_alpha() => (ExtendedColorType::Rgba8, image.to_rgba8().as_raw().clone()),
        _ => (ExtendedColorType::Rgb8, image.to_rgb8().as_raw().clone()),
    }
}

/// 把 16bit 像素（本机字节序的 u16 切片）展开为字节切片。
fn u16_native_bytes(values: &[u16]) -> Vec<u8> {
    values.iter().copied().flat_map(u16::to_ne_bytes).collect()
}

/// 取 WebP 编码用的 8 位像素字节：WebP 只有 8 位色深，16 位输入在此降位。
fn webp_pixel_buffer(image: &DynamicImage) -> (ExtendedColorType, Vec<u8>) {
    match image.color() {
        ColorType::L8 | ColorType::L16 => (ExtendedColorType::L8, image.to_luma8().into_raw()),
        ColorType::La8 | ColorType::La16 => {
            (ExtendedColorType::La8, image.to_luma_alpha8().into_raw())
        }
        ColorType::Rgb8 | ColorType::Rgb16 => (ExtendedColorType::Rgb8, image.to_rgb8().into_raw()),
        ColorType::Rgba8 | ColorType::Rgba16 => {
            (ExtendedColorType::Rgba8, image.to_rgba8().into_raw())
        }
        other if other.has_alpha() => (ExtendedColorType::Rgba8, image.to_rgba8().into_raw()),
        _ => (ExtendedColorType::Rgb8, image.to_rgb8().into_raw()),
    }
}

/// 先写同目录临时文件再重命名，避免失败留下半截输出。
fn write_atomic(target: &Path, bytes: &[u8]) -> Result<u64> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("创建输出目录 {}", parent.display()))?;

    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("output");
    let temp = parent.join(format!(".{name}.{}.tmp", std::process::id()));

    if let Err(error) = fs::write(&temp, bytes) {
        let _ = fs::remove_file(&temp);
        return Err(error).with_context(|| format!("写入临时文件 {}", temp.display()));
    }

    match fs::rename(&temp, target) {
        Ok(()) => Ok(u64::try_from(bytes.len()).expect("字节数不超过 u64")),
        Err(error) => {
            let _ = fs::remove_file(&temp);
            Err(error).with_context(|| format!("替换输出 {}", target.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageReader;

    /// 测试临时目录：断言失败时由 Drop 清理，避免残留测试垃圾。
    #[derive(Debug)]
    struct TempDir(PathBuf);

    impl std::ops::Deref for TempDir {
        type Target = Path;

        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl AsRef<Path> for TempDir {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir(name: &str) -> TempDir {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp-tests")
            .join(format!("image-convert-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn write_png(path: &Path, width: u32, height: u32) {
        let image = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            width,
            height,
            image::Rgb([10, 20, 30]),
        ));
        image
            .save_with_format(path, image::ImageFormat::Png)
            .unwrap();
    }

    fn options(inputs: Vec<PathBuf>, output_dir: Option<PathBuf>) -> ConvertOptions {
        ConvertOptions {
            inputs,
            output_dir,
            format: "webp".parse().unwrap(),
            quality: 85,
            depth: 0,
            jobs: 1,
            overwrite: false,
            dry_run: false,
            optimize: false,
            metadata: MetadataMode::Keep,
        }
    }

    #[test]
    fn collect_images_respects_depth() {
        let root = temp_dir("depth");
        let _ = fs::create_dir_all(root.join("sub/deep"));
        write_png(&root.join("a.png"), 1, 1);
        write_png(&root.join("sub/b.png"), 1, 1);
        write_png(&root.join("sub/deep/c.png"), 1, 1);

        let names = |depth: u8| {
            let mut paths: Vec<String> = collect_images(std::slice::from_ref(&root), depth)
                .unwrap()
                .into_iter()
                .map(|image| image.path.to_string_lossy().into_owned())
                .collect();
            paths.sort();
            paths
        };

        assert_eq!(names(0).len(), 1);
        assert_eq!(names(1).len(), 2);
        assert_eq!(names(2).len(), 3);
    }

    #[test]
    fn explicit_files_are_accepted_and_dir_scan_is_filtered() {
        let root = temp_dir("filter");
        let _ = fs::create_dir_all(root.join("sub"));
        write_png(&root.join("sub/keep.png"), 1, 1);
        fs::write(root.join("sub/ignore.txt"), b"x").unwrap();
        write_png(&root.join("explicit.png"), 1, 1);

        let collected = collect_images(&[root.join("sub"), root.join("explicit.png")], 0).unwrap();
        let paths: Vec<String> = collected
            .iter()
            .map(|image| image.path.to_string_lossy().into_owned())
            .collect();
        assert!(paths.iter().any(|path| path.ends_with("keep.png")));
        assert!(!paths.iter().any(|path| path.ends_with("ignore.txt")));
        assert!(paths.iter().any(|path| path.ends_with("explicit.png")));
    }

    #[test]
    fn run_converts_png_to_webp_and_decodes_back() {
        let root = temp_dir("convert");
        let source = root.join("photo.png");
        write_png(&source, 4, 3);
        let out = root.join("out");

        let outcomes = run(&options(vec![source], Some(out))).unwrap();
        assert_eq!(outcomes.len(), 1);
        assert!(matches!(outcomes[0], ConvertOutcome::Success { .. }));

        let target = outcomes[0].target().to_path_buf();
        assert!(target.exists());
        let decoded = ImageReader::open(&target).unwrap().decode().unwrap();
        assert_eq!(decoded.dimensions(), (4, 3));
    }

    #[test]
    fn run_skips_existing_unless_overwrite() {
        let root = temp_dir("skip");
        let source = root.join("photo.png");
        write_png(&source, 2, 2);
        let out = root.join("out");
        let _ = fs::create_dir_all(&out);
        write_png(&out.join("photo.webp"), 9, 9);

        let outcomes = run(&options(vec![source.clone()], Some(out.clone()))).unwrap();
        assert!(matches!(outcomes[0], ConvertOutcome::Skipped { .. }));

        let mut overwrite = options(vec![source], Some(out));
        overwrite.overwrite = true;
        let outcomes = run(&overwrite).unwrap();
        assert!(matches!(outcomes[0], ConvertOutcome::Success { .. }));
    }

    #[test]
    fn run_dry_run_plans_without_writing() {
        let root = temp_dir("dry");
        let source = root.join("photo.png");
        write_png(&source, 2, 2);
        let out = root.join("out");

        let mut dry = options(vec![source], Some(out));
        dry.dry_run = true;
        let outcomes = run(&dry).unwrap();
        assert!(matches!(outcomes[0], ConvertOutcome::Planned { .. }));
        assert!(!outcomes[0].target().exists());
    }

    /// dry-run 与实跑必须预留同一批目标：同名源在计划里就要拿到 `-1` 后缀。
    ///
    /// 直接比对两个函数而不是解析 stdout：报告行按 120 列截断，长路径会把目标切掉。
    #[test]
    fn dry_run_and_real_run_reserve_the_same_targets() {
        let root = temp_dir("dry-collision");
        let first = root.join("a");
        let second = root.join("b");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        write_png(&first.join("photo.png"), 2, 2);
        write_png(&second.join("photo.png"), 2, 2);

        let images = collect_images(&[first, second], 0).unwrap();
        let opts = options(Vec::new(), Some(root.join("out")));

        let planned: Vec<PathBuf> = plan_dry_run(&images, &opts, "webp")
            .into_iter()
            .map(|outcome| outcome.target().to_path_buf())
            .collect();
        let tasks: Vec<PathBuf> = plan_tasks(&images, &opts, "webp")
            .into_iter()
            .map(|task| match task {
                Task::Convert { target, .. } => target,
                Task::Failed { error, .. } => panic!("同名源不应规划失败：{error}"),
            })
            .collect();

        assert_eq!(planned, tasks, "计划与实跑必须预留同一批目标");
        assert_eq!(planned.len(), 2);
        assert_ne!(planned[0], planned[1], "同名源必须拿到不同目标");
        assert!(planned.iter().any(|path| path.ends_with("photo.webp")));
        assert!(planned.iter().any(|path| path.ends_with("photo-1.webp")));
    }

    #[test]
    fn run_reports_decode_failure_without_stopping() {
        let root = temp_dir("fail");
        let bad = root.join("bad.png");
        fs::write(&bad, b"not an image").unwrap();
        let good = root.join("good.png");
        write_png(&good, 2, 2);
        let out = root.join("out");

        let outcomes = run(&options(vec![bad, good], Some(out))).unwrap();
        assert_eq!(outcomes.len(), 2);
        assert!(
            outcomes
                .iter()
                .any(|outcome| matches!(outcome, ConvertOutcome::Failed { .. }))
        );
        assert!(
            outcomes
                .iter()
                .any(|outcome| matches!(outcome, ConvertOutcome::Success { .. }))
        );
    }

    #[test]
    fn run_resolves_in_batch_collisions() {
        let root = temp_dir("collide");
        let a = root.join("a");
        let b = root.join("b");
        let _ = fs::create_dir_all(&a);
        let _ = fs::create_dir_all(&b);
        write_png(&a.join("photo.png"), 2, 2);
        write_png(&b.join("photo.png"), 2, 2);
        let out = root.join("out");

        let outcomes = run(&options(
            vec![a.join("photo.png"), b.join("photo.png")],
            Some(out.clone()),
        ))
        .unwrap();
        assert_eq!(outcomes.len(), 2);
        let targets: Vec<String> = outcomes
            .iter()
            .map(|outcome| outcome.target().to_string_lossy().into_owned())
            .collect();
        assert!(targets.contains(&out.join("photo.webp").to_string_lossy().into_owned()));
        assert!(targets.contains(&out.join("photo-1.webp").to_string_lossy().into_owned()));
    }

    #[test]
    fn optimize_produces_valid_png() {
        let root = temp_dir("optimize");
        let source = root.join("photo.png");
        write_png(&source, 4, 3);

        let mut opts = options(vec![source], Some(root.join("out")));
        opts.format = "png".parse().unwrap();
        opts.optimize = true;
        let outcomes = run(&opts).unwrap();

        assert_eq!(outcomes.len(), 1);
        assert!(
            matches!(outcomes[0], ConvertOutcome::Success { .. }),
            "PNG 优化编码应成功：{:?}",
            outcomes[0]
        );
        let decoded = ImageReader::open(outcomes[0].target())
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.dimensions(), (4, 3));
    }

    /// 造一个带 EXIF 的 PNG 源文件，返回其路径。
    fn write_png_with_exif(path: &Path) {
        let image =
            DynamicImage::ImageRgb8(image::RgbImage::from_pixel(2, 2, image::Rgb([1, 2, 3])));
        let (width, height) = image.dimensions();
        let mut cursor = std::io::Cursor::new(Vec::new());
        let mut encoder =
            PngEncoder::new_with_quality(&mut cursor, CompressionType::Fast, FilterType::Adaptive);
        encoder.set_exif_metadata(b"EXIF-TEST".to_vec()).unwrap();
        encoder
            .write_image(
                image.to_rgb8().as_raw(),
                width,
                height,
                ExtendedColorType::Rgb8,
            )
            .unwrap();
        fs::write(path, cursor.into_inner()).unwrap();
    }

    #[test]
    fn keep_metadata_round_trips_exif_for_png() {
        let root = temp_dir("meta-keep-exif");
        let source = root.join("photo.png");
        write_png_with_exif(&source);

        let mut opts = options(vec![source], Some(root.join("out")));
        opts.format = "png".parse().unwrap();
        opts.metadata = MetadataMode::Keep;
        let outcomes = run(&opts).unwrap();
        assert!(matches!(outcomes[0], ConvertOutcome::Success { .. }));

        let metadata = crate::metadata::read_metadata(outcomes[0].target()).unwrap();
        assert_eq!(metadata.exif.as_deref(), Some(b"EXIF-TEST".as_slice()));
    }

    #[test]
    fn keep_metadata_round_trips_exif_for_jpeg_and_webp() {
        // 「能保留就保留」：jpg / webp 的编码器都支持 EXIF，不能被静默丢弃。
        for format in ["jpg", "webp"] {
            let root = temp_dir(&format!("meta-keep-exif-{format}"));
            let source = root.join("photo.png");
            write_png_with_exif(&source);

            let mut opts = options(vec![source], Some(root.join("out")));
            opts.format = format.parse().unwrap();
            opts.metadata = MetadataMode::Keep;
            let outcomes = run(&opts).unwrap();
            assert!(
                matches!(outcomes[0], ConvertOutcome::Success { .. }),
                "{format} 转换应成功：{:?}",
                outcomes[0]
            );

            let metadata = crate::metadata::read_metadata(outcomes[0].target()).unwrap();
            let exif = metadata.exif.expect("输出应保留 EXIF");
            assert!(
                exif.windows(b"EXIF-TEST".len())
                    .any(|window| window == b"EXIF-TEST"),
                "{format} 的 EXIF 内容丢失：{exif:?}"
            );
        }
    }

    #[test]
    fn strip_metadata_drops_exif_for_png() {
        let root = temp_dir("meta-strip-exif");
        let source = root.join("photo.png");
        write_png_with_exif(&source);

        let mut opts = options(vec![source], Some(root.join("out")));
        opts.format = "png".parse().unwrap();
        opts.metadata = MetadataMode::Strip;
        let outcomes = run(&opts).unwrap();
        assert!(matches!(outcomes[0], ConvertOutcome::Success { .. }));

        let metadata = crate::metadata::read_metadata(outcomes[0].target()).unwrap();
        assert_eq!(metadata.exif, None);
    }

    #[test]
    fn list_metadata_reports_plain_png() {
        let root = temp_dir("meta-list");
        let source = root.join("photo.png");
        write_png(&source, 2, 2);

        let opts = options(vec![source], None);
        let mut out = Vec::new();
        list_metadata(&opts, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("无元数据"), "输出应为无元数据：{text}");
    }

    #[test]
    fn keep_metadata_converts_png_without_metadata() {
        let root = temp_dir("meta-keep");
        let source = root.join("photo.png");
        write_png(&source, 2, 2);

        let outcomes = run(&options(vec![source], Some(root.join("out")))).unwrap();
        assert_eq!(outcomes.len(), 1);
        assert!(matches!(outcomes[0], ConvertOutcome::Success { .. }));
    }
}
