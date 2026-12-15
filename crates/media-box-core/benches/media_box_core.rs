//! media-box-core 的进程内基准：日志解析、进度节流、场景采样、统计、
//! 滤镜图拼接与 CRF 搜索状态机。
//!
//! 硬约束：**不启动 ffmpeg / ffprobe 或任何子进程**。所有被测代码只做纯计算
//! 或本地目录扫描；依赖外部二进制的阶段（探测、编码、VMAF 测量）不属于基准范围。
//!
//! 运行：`cargo bench -p media-box-core`（墙钟）；
//! `cargo bench -p media-box-core --features hotpath-alloc -- --test --exact <id>`
//! 配合 `HOTPATH_CRITERION_ITERATIONS` 输出固定次数的剖析报告。

// 基准脚手架：合成数据生成里的 `as` 与合成数据构造里的 expect 都是刻意的，
// 逐行收敛只会让数据构造变难读。
#![expect(
    clippy::as_conversions,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "基准脚本只构造确定性合成数据，数值范围由构造处人眼可验证"
)]

use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hotpath::criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use media_box_core::byte_size::ByteSize;
use media_box_core::crf_search::{CrfSearcher, RoundRecord, SampleMeasurer, SearchJournal};
use media_box_core::media_scan::collect_videos;
use media_box_core::output_spec::OutputSpec;
use media_box_core::probe::SourceMeta;
use media_box_core::progress::{FfmpegProgressLineParser, FfmpegProgressSample};
use media_box_core::progress::{MIN_DELTA_PERCENT, ProgressEmitter};
use media_box_core::resolution::Resolution;
use media_box_core::scene_detect::{SceneCutDetectionRecord, parse_scdet_log_line};
use media_box_core::scene_sampler::SceneSampler;
use media_box_core::stats::f64_median;
use media_box_core::value::{ConstantRateFactor, FrameRatePerSecond, VmafScore};
use media_box_core::vmaf::{VmafMeasureMode, filter_graph, parse_score};
use media_box_core::ydif_probe::parse_ydif_value_from_line;
use media_box_core::ydif_stats::YdifValueSeries;
use media_box_core::ydif_stats::representative_mean;

/// 简单的线性同余伪随机数：基准数据要确定，不引入 rand 依赖。
fn lcg(seed: u64) -> impl FnMut() -> f64 {
    let mut state = seed;
    move || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) as f64 / (u64::MAX >> 33) as f64
    }
}

fn tuned(
    mut group: hotpath::criterion::BenchmarkGroup<'_>,
) -> hotpath::criterion::BenchmarkGroup<'_> {
    group
        .sample_size(50)
        .warm_up_time(Duration::from_millis(400))
        .measurement_time(Duration::from_millis(1_500));
    group
}

/// 仓库内的真实 ffmpeg -progress 输出样本（与 progress.rs 的解析契约对应）。
const PROGRESS_SAMPLE: &str =
    include_str!("../../../ffmpeg_examples/ffmpeg progress pipe example.txt");

fn bench_progress(c: &mut Criterion) {
    let lines: Vec<&str> = PROGRESS_SAMPLE.lines().collect();
    let total_bytes = PROGRESS_SAMPLE.len() as u64;

    // 样本文件必须真的产出进度样本，避免解析器回归成恒返回 None 后基准照常变快。
    let mut probe = FfmpegProgressLineParser::default();
    let parsed_samples = lines
        .iter()
        .filter(|line| probe.push_line(line).is_some())
        .count();
    assert_eq!(parsed_samples, 4, "样本文件应解析出 4 条进度样本");

    let mut group = tuned(c.benchmark_group("progress"));
    group.throughput(Throughput::Bytes(total_bytes));

    group.bench_function("parse", |b| {
        b.iter(|| {
            let mut parser = FfmpegProgressLineParser::default();
            for line in &lines {
                black_box(parser.push_line(line));
            }
            black_box(parser.total_size_bytes())
        });
    });

    // 真实节奏：600 个样本覆盖 600s 媒体，按 8 倍速折算，每步墙钟推进 125ms。
    let total = Duration::from_secs(600);
    let samples: Vec<FfmpegProgressSample> = (1..=600)
        .map(|step| FfmpegProgressSample::new(step * 1_000_000))
        .collect();
    let elapsed_per_step = Duration::from_millis(125);

    // ETA 路径必须真的被走到：墙钟累计 75s，跨过 15s 速度窗口并进入 100% 短路分支。
    let mut probe_emitter = ProgressEmitter::new(None, total, MIN_DELTA_PERCENT);
    let mut saw_eta = false;
    for (index, sample) in samples.iter().enumerate() {
        let elapsed = elapsed_per_step * (index as u32 + 1);
        if let Some(snapshot) = probe_emitter.update(*sample, elapsed) {
            saw_eta |= snapshot.eta().is_some();
        }
    }
    assert!(saw_eta, "emit 样本必须覆盖 ETA 估算路径");

    // parse 按字节计吞吐；emit 处理的是样本，不能沿用字节口径
    // （Criterion 在注册 bench_function 时捕获吞吐量，见 bench_scan）。
    group.throughput(Throughput::Elements(samples.len() as u64));
    group.bench_function("emit", |b| {
        b.iter(|| {
            let mut emitter = ProgressEmitter::new(None, total, MIN_DELTA_PERCENT);
            for (index, sample) in samples.iter().enumerate() {
                // 墙钟必须随样本累计：传常量会让 span 恒为 0，ETA 永远停在
                // warmup（< ETA_MIN_SPAN），窗口也永不淘汰，等于没测这条路径。
                let elapsed = elapsed_per_step * (index as u32 + 1);
                black_box(emitter.update(*sample, elapsed));
            }
        });
    });

    group.finish();
}

fn bench_log_parse(c: &mut Criterion) {
    // scdet 日志：真实行与噪声行各半。
    let mut scdet_lines = Vec::with_capacity(2_000);
    for index in 0..1_000u32 {
        scdet_lines.push(format!(
            "[scdet @ 000001] lavfi.scd.score: {}, lavfi.scd.time: {}",
            0.1 + f64::from(index % 80) / 100.0,
            f64::from(index) * 1.8
        ));
        scdet_lines.push(format!("frame= {} fps= 45 q=-1.0 size=256KiB", index * 3));
    }

    let mut ydif_lines = Vec::with_capacity(2_000);
    for index in 0..1_000u32 {
        ydif_lines.push(format!("frame:{index} pts:{index} pts_time:{index}.5"));
        ydif_lines.push(format!(
            "lavfi.signalstats.YDIF={}",
            2.0 + f64::from(index % 100) / 50.0
        ));
    }

    // libvmaf 的 -v info stderr：正文 + 结尾一行最终分数 + 少量收尾行。
    let mut vmaf_lines: Vec<String> = (0..2_000u32)
        .map(|index| format!("VMAF frame {index} score: 90.0{index:02}"))
        .collect();
    vmaf_lines.push("VMAF score: 92.3456".to_owned());
    vmaf_lines.push("Parsed_libvmaf_0: all frames processed".to_owned());
    vmaf_lines.push("frame= 1234 fps= 45".to_owned());

    // 真实行必须全部解析成功、噪声行必须全部被拒，防止解析器回归后基准失真。
    let scdet_parsed = scdet_lines
        .iter()
        .filter(|line| parse_scdet_log_line(line).is_some())
        .count();
    assert_eq!(scdet_parsed, 1_000, "scdet 真实行应全部解析成功");
    let ydif_parsed = ydif_lines
        .iter()
        .filter(|line| parse_ydif_value_from_line(line).is_some())
        .count();
    assert_eq!(ydif_parsed, 1_000, "ydif 真实行应全部解析成功");

    // scdet / ydif 各逐行扫 2000 行，按各自行数计吞吐量（element 是行，不是解析成功的记录）。
    let mut group = tuned(c.benchmark_group("log-parse"));
    group.throughput(Throughput::Elements(scdet_lines.len() as u64));
    group.bench_function("scdet", |b| {
        b.iter(|| {
            for line in &scdet_lines {
                black_box(parse_scdet_log_line(line));
            }
        });
    });
    group.throughput(Throughput::Elements(ydif_lines.len() as u64));
    group.bench_function("ydif", |b| {
        b.iter(|| {
            for line in &ydif_lines {
                black_box(parse_ydif_value_from_line(line));
            }
        });
    });
    group.finish();

    // parse_score 从尾部反向扫描，通常只读末尾几行：单独成组且不设吞吐量，
    // 避免套用 scdet 的 2000 elements 严重高估。
    assert_eq!(
        parse_score(&vmaf_lines),
        Some(92.3456),
        "末尾最终分数应被解析出来"
    );
    let mut group = tuned(c.benchmark_group("vmaf-score"));
    group.bench_function("parse", |b| b.iter(|| parse_score(black_box(&vmaf_lines))));
    group.finish();
}

fn bench_sampler(c: &mut Criterion) {
    // 两小时的视频、每 3.6s 一个切点：切点间隔大于 1s 合并阈值，因此各自独立；
    // 场景 3.6s 长于 2s 下限，过滤后仍有大量有效场景，覆盖排序取 3 的高成本路径。
    let records: Vec<SceneCutDetectionRecord> = (0..2_000)
        .map(|index| {
            SceneCutDetectionRecord::new(
                0.1 + f64::from(index % 80) / 100.0,
                f64::from(index) * 3.6,
            )
        })
        .collect();
    let total = Duration::from_secs(7_200);
    let sampler = SceneSampler::default();

    // 回退路径必须真的产出样本，避免无切点分支退化后基准仍照常计时。
    let fallback = sampler
        .samples(total, || Ok(Vec::new()))
        .expect("回退采样成功");
    assert!(!fallback.is_empty(), "无切点回退应产出样本");

    let mut group = tuned(c.benchmark_group("sampler"));
    group.throughput(Throughput::Elements(records.len() as u64));
    group.bench_function("plan", |b| {
        // 切点克隆放在不计时的 setup 里：计时区间只包含 samples() 的规划工作。
        b.iter_batched(
            || records.clone(),
            |records| {
                let planned = sampler.samples(total, || Ok(records)).expect("采样成功");
                // 锁定高成本路径：场景规划样本均短于 20s，回退采样固定取 20s 窗口。
                assert!(
                    !planned.is_empty()
                        && planned
                            .iter()
                            .all(|sample| sample.duration() < Duration::from_secs(20)),
                    "应走场景规划而非回退采样：{planned:?}"
                );
                black_box(planned)
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();

    // 回退路径只看总时长、不遍历切点，单独成组且不设吞吐量。
    let mut group = tuned(c.benchmark_group("sampler/fallback"));
    group.bench_function("no-cuts", |b| {
        b.iter(|| black_box(sampler.samples(total, || Ok(Vec::new())).expect("采样成功")));
    });
    group.finish();
}

fn bench_stats(c: &mut Criterion) {
    let mut random = lcg(0x5EED);
    let noisy: Vec<f64> = (0..600).map(|_| 4.0 + 8.0 * random()).collect();
    let large: Vec<f64> = (0..10_001).map(|_| random() * 1000.0).collect();

    let mut group = tuned(c.benchmark_group("stats"));

    group.bench_function("median/3", |b| {
        b.iter_batched(
            || vec![3.0, 1.0, 2.0],
            |mut data: Vec<f64>| f64_median(&mut data),
            BatchSize::SmallInput,
        );
    });

    group.bench_function("median/101", |b| {
        let data: Vec<f64> = (0..101).map(|_| random()).collect();
        b.iter_batched(
            || data.clone(),
            |mut data: Vec<f64>| f64_median(&mut data),
            BatchSize::SmallInput,
        );
    });

    group.bench_function("median/10001", |b| {
        b.iter_batched(
            || large.clone(),
            |mut data: Vec<f64>| f64_median(&mut data),
            BatchSize::SmallInput,
        );
    });

    let series = YdifValueSeries::from_values(noisy.clone());
    group.bench_function("ydif/confidence", |b| {
        b.iter(|| black_box(series.confidence()));
    });

    let series_pair = [
        YdifValueSeries::from_values(vec![2.0; 600]),
        YdifValueSeries::from_values(vec![6.0; 600]),
        YdifValueSeries::from_values(noisy),
    ];
    group.bench_function("film-grain/representative", |b| {
        b.iter(|| black_box(representative_mean(&series_pair)));
    });

    group.finish();
}

fn spec(
    source_resolution: Resolution,
    source_fps: f64,
    user_resolution: Option<Resolution>,
    user_fps: Option<f64>,
) -> OutputSpec {
    let meta = SourceMeta::new(
        source_resolution,
        None,
        FrameRatePerSecond::new(source_fps).expect("基准帧率合法"),
        Duration::ZERO,
        ByteSize::b(0),
    );
    OutputSpec::resolve(
        meta,
        user_resolution,
        user_fps.map(|value| FrameRatePerSecond::new(value).expect("基准帧率合法")),
    )
}

fn reduced_settings() -> OutputSpec {
    spec(Resolution::Uhd, 60.0, Some(Resolution::Fhd), Some(30.0))
}

fn unchanged_settings() -> OutputSpec {
    spec(Resolution::Fhd, 24.0, None, None)
}

fn bench_filter(c: &mut Criterion) {
    let reduced = reduced_settings();
    let unchanged = unchanged_settings();

    let mut group = tuned(c.benchmark_group("filter"));

    // 输入一律套 black_box：OutputSpec 是 Copy 的循环不变量，纯函数的结果
    // 会被编译器提升到循环外，只剩 Criterion 的循环开销（见被删除的 438ps 基准）。
    group.bench_function("video-filter/reduced", |b| {
        b.iter(|| black_box(black_box(reduced).video_filter()));
    });
    group.bench_function("video-filter/unchanged", |b| {
        b.iter(|| black_box(black_box(unchanged).video_filter()));
    });
    group.bench_function("is-reduced", |b| {
        b.iter(|| black_box(black_box(reduced).is_reduced()));
    });

    group.bench_function("vmaf-graph/same-spec", |b| {
        b.iter(|| black_box(filter_graph(VmafMeasureMode::SameSpec, black_box(&reduced))));
    });
    group.bench_function("vmaf-graph/full-spec", |b| {
        b.iter(|| black_box(filter_graph(VmafMeasureMode::FullSpec, black_box(&reduced))));
    });

    group.finish();
}

fn bench_value(c: &mut Criterion) {
    let mut group = tuned(c.benchmark_group("value"));

    group.bench_function("crf/new", |b| {
        b.iter(|| black_box(ConstantRateFactor::new(black_box(18.25))));
    });
    group.bench_function("crf/parse", |b| {
        b.iter(|| black_box(black_box("18.25").parse::<ConstantRateFactor>()));
    });
    group.bench_function("resolution/parse", |b| {
        b.iter(|| black_box(black_box("1920x1080").parse::<Resolution>()));
    });

    group.finish();
}

/// 基准用的临时目录树：根 + 4 层子目录，每个目录 4 个子目录、3 个混合扩展名文件
/// （mp4/mkv 会被 `collect_videos` 收集，txt 被扩展名过滤），共 341 个目录、
/// 1023 个物理文件，其中 682 个视频文件。放在 crate 的 `.tmp-tests/` 下
/// （与测试约定一致），Drop 时自动删除。
const SCAN_TREE_BRANCHING: usize = 4;
/// 目录树里的文件扩展名：前两个是视频扩展名，txt 用于覆盖扩展名过滤。
const SCAN_TREE_EXTENSIONS: [&str; 3] = ["mp4", "mkv", "txt"];
const SCAN_TREE_VIDEO_EXTENSIONS: usize = 2;

struct ScanTree {
    root: PathBuf,
    /// 全树：1 + 4 + 16 + 64 + 256 = 341 个目录 × 2 个视频文件 = 682 个被收集元素。
    video_count: usize,
    /// `Some(1)` 只覆盖根与 4 个一级子目录：5 × 2 = 10 个视频文件。
    depth_one_video_count: usize,
}

impl ScanTree {
    fn build() -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".tmp-tests")
            .join(format!("bench-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        let mut video_count = 0usize;
        walk(&root, 4, &mut video_count).expect("构建扫描基准目录树失败");
        let depth_one_video_count = SCAN_TREE_VIDEO_EXTENSIONS * (1 + SCAN_TREE_BRANCHING);

        Self {
            root,
            video_count,
            depth_one_video_count,
        }
    }
}

/// 递归建目录与文件，只统计会被 `collect_videos` 收集的视频文件数。
fn walk(dir: &Path, depth: u8, video_count: &mut usize) -> Result<(), std::io::Error> {
    std::fs::create_dir_all(dir)?;
    for (index, extension) in SCAN_TREE_EXTENSIONS.iter().enumerate() {
        std::fs::write(
            dir.join(format!("file-{index}.{extension}")),
            b"benchmark payload",
        )?;
        if index < SCAN_TREE_VIDEO_EXTENSIONS {
            *video_count += 1;
        }
    }
    if depth > 0 {
        for sub in 0..SCAN_TREE_BRANCHING as u8 {
            walk(&dir.join(format!("sub-{sub}")), depth - 1, video_count)?;
        }
    }
    Ok(())
}

impl Drop for ScanTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn bench_scan(c: &mut Criterion) {
    let tree = ScanTree::build();

    // 吞吐量按每个基准实际收集的视频文件数分别设置：Criterion 在注册时捕获 group 的
    // 吞吐量，因此这里在每次 bench_function 之前切换，两个基准不会互相套用。
    // txt 文件被扩展名过滤，不计入 element；断言结果数量同时锁住扩展名过滤与递归深度。
    let mut group = tuned(c.benchmark_group("scan"));
    group.measurement_time(Duration::from_secs(3));

    group.throughput(Throughput::Elements(tree.video_count as u64));
    group.bench_function("collect/unlimited", |b| {
        b.iter(|| {
            let files =
                collect_videos(std::slice::from_ref(&tree.root), None).expect("全树扫描不应失败");
            assert_eq!(files.len(), tree.video_count, "全树扫描应收集全部视频文件");
            black_box(files)
        });
    });

    group.throughput(Throughput::Elements(tree.depth_one_video_count as u64));
    group.bench_function("collect/depth-1", |b| {
        b.iter(|| {
            let files = collect_videos(std::slice::from_ref(&tree.root), Some(1))
                .expect("一层扫描不应失败");
            assert_eq!(
                files.len(),
                tree.depth_one_video_count,
                "一层扫描应只覆盖根与一级子目录"
            );
            black_box(files)
        });
    });

    group.finish();
}

/// 合成测量曲线：`S(c) = 100 - slope·(c-10)`，`F(c) = S(c) - gap`。
/// 每次测量是纯计算——真实的编码 + VMAF 成本由测量次数预算测试覆盖。
struct LinearCurve {
    slope: f64,
    gap: f64,
}

impl SampleMeasurer for LinearCurve {
    fn measure(&mut self, crf: ConstantRateFactor) -> anyhow::Result<Option<f64>> {
        Ok(Some(100.0 - self.slope * (crf.as_f64() - 10.0)))
    }

    fn measure_full_spec(&mut self, crf: ConstantRateFactor) -> anyhow::Result<Option<f64>> {
        Ok(Some(100.0 - self.slope * (crf.as_f64() - 10.0) - self.gap))
    }
}

struct SilentJournal;

impl SearchJournal for SilentJournal {
    fn round(&mut self, _record: RoundRecord) {}
    fn note(&mut self, _message: &str) {}
    fn warning(&mut self, _message: &str) {}
}

#[expect(
    clippy::fn_params_excessive_bools,
    reason = "基准参数组合的薄封装，dual_spec 对应会话的双/单口径开关"
)]
fn run_search(target: f64, slope: f64, gap: f64, dual_spec: bool) -> f64 {
    CrfSearcher::new(
        VmafScore::new(target).expect("目标合法"),
        Resolution::Fhd.pixels(),
        dual_spec,
    )
    .search(&mut LinearCurve { slope, gap }, &mut SilentJournal)
    .expect("搜索成功")
    .crf
    .as_f64()
}

fn bench_crf_search(c: &mut Criterion) {
    let mut group = tuned(c.benchmark_group("crf-search"));

    group.bench_function("dual-spec/target-88", |b| {
        b.iter(|| black_box(run_search(88.0, 0.8, 1.0, true)));
    });
    group.bench_function("dual-spec/target-70", |b| {
        b.iter(|| black_box(run_search(70.0, 0.8, 1.0, true)));
    });
    group.bench_function("dual-spec/steep", |b| {
        b.iter(|| black_box(run_search(88.0, 2.0, 1.0, true)));
    });
    group.bench_function("single-spec/target-88", |b| {
        b.iter(|| black_box(run_search(88.0, 0.8, 1.0, false)));
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_progress,
    bench_log_parse,
    bench_sampler,
    bench_stats,
    bench_filter,
    bench_value,
    bench_scan,
    bench_crf_search
);
criterion_main!(benches);
