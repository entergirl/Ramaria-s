//! crates/ramaria-eval/src/scale.rs - Ramaria 规模测量
//!
//! 设计特点:
//! - 单目标测量：把库与配置复制到输出目录后再装配引擎，基线只读不改
//! - 工作副本两模式：schema 一致时只修补迁移校验和，否则按当前 migration 重建后灌入
//! - 冷/热两段：冷为新建引擎后首次召回（走存储直读 BM25 回退，不构建索引），热为索引完成后的重复召回
//! - 索引重建单独计时，构建期由 25ms 后台线程采样 RSS 峰值
//! - 语料戳开销走 `ensure_index_loaded` 的已加载路径，不绕过代次检查
//! - 产物只含数值与条件，不含查询原文、记忆文本与数据库绝对路径

use std::path::{Path, PathBuf};
use std::time::Duration;

use ramaria_core::config::RamariaConfig;
use ramaria_core::error::{RamariaError, RamariaResult};
use ramaria_core::types::BackendConfig;
use serde::Serialize;

mod phase;
pub(crate) mod probe;
mod report;
mod stats;
pub(crate) mod work;

#[cfg(test)]
mod tests;

use phase::{cold_phase, display_bytes, measure_phase};
use probe::{first_persona, load_counts, load_vector_stats, read_backend_config};
use work::{
    WorkDbMode, file_bytes_and_sha, hex_digest, parse_config, prepare_work, read_optional,
    read_schema_version, resolve_config, resolve_target,
};

/// 产物类型标识（`scale.json` 的 `kind`）。
pub const SCALE_KIND: &str = "ramaria_eval_scale";

/// 产物 schema 版本。
pub const SCALE_SCHEMA_VERSION: u32 = 1;

/// 缺省冷跑次数。
pub const DEFAULT_COLD_RUNS: u32 = 3;

/// 缺省热跑次数。
pub const DEFAULT_WARM_RUNS: u32 = 20;

/// 缺省输出根（实际产物目录再拼 label）。
pub const DEFAULT_OUTPUT_ROOT: &str = ".eval/scale";

/// 缺省查询（通用中文问句，不写入产物）。
pub const DEFAULT_QUERIES: [&str; 3] = [
    "最近发生了什么值得记住的事",
    "我们上次聊到的内容还记得吗",
    "你最近的心情怎么样",
];

/// RSS 采样间隔。
const RSS_SAMPLE_INTERVAL: Duration = Duration::from_millis(25);

/// 复制到工作目录后的库文件名。
const WORK_DB_FILE: &str = "ramaria.db";

/// 工作目录下的源库副本（规范化完成后删除）。
const WORK_SOURCE_FILE: &str = "source.db";

/// 复制到工作目录后的配置文件名。
const WORK_CONFIG_FILE: &str = "config.toml";

// =========================================================
// 选项与产物类型
// =========================================================

/// 规模测量选项。
///
/// 字段约定:
/// - `target`: 基线目录（读取其 `ramaria.db` 与 `config.toml`）或单库文件（配置取同目录）；
/// - `label`: 产物子目录名与报告档位名，缺省取目录名 / 文件名去扩展名；
/// - `cold_runs`: 冷跑次数，每次新建引擎后测首次召回；
/// - `warm_runs`: 热跑与语料戳计时次数；
/// - `queries`: 召回查询，可重复；为空时使用 [`DEFAULT_QUERIES`]；
/// - `config`: 可选的配置覆盖文件，给出时替换目标目录配置；
/// - `output`: 产物目录，缺省 `.eval/scale/<label>`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaleOptions {
    pub target: PathBuf,
    pub label: Option<String>,
    pub cold_runs: u32,
    pub warm_runs: u32,
    pub queries: Vec<String>,
    pub config: Option<PathBuf>,
    pub output: Option<PathBuf>,
}

impl Default for ScaleOptions {
    /// 创建缺省选项（无目标，冷/热次数取缺省值）。
    fn default() -> Self {
        Self {
            target: PathBuf::new(),
            label: None,
            cold_runs: DEFAULT_COLD_RUNS,
            warm_runs: DEFAULT_WARM_RUNS,
            queries: Vec::new(),
            config: None,
            output: None,
        }
    }
}

/// 测量条件（同机对照的输入前提）。
///
/// 字段约定:
/// - `app_version` / `os` / `arch`: 构建与平台标识；
/// - `cpu_cores` / `total_memory_bytes`: 宿主规模，取不到时为 `None`；
/// - `cold_definition` / `warm_definition`: 冷热的文字口径，避免读者误判缓存状态；
/// - `config_sha256`: 生效 `config.toml` 的内容哈希；
/// - `config_override`: 是否用 `--config` 覆盖了目标目录配置；
/// - 检索与衰减开关取生效配置的取值；
/// - `embedding_model_id_present` / `embedding_model_path_present`: 仅记录是否存在；
/// - `embedding_model_file`: 嵌入模型路径只保留文件名；
/// - `source_schema_version`: 源库记录的 `schema_version`；
/// - `work_db_mode`: 工作库取得方式（`checksum_patch` / `schema_rebuild`）；
/// - `work_db_normalized`: 是否逐表重建后灌入数据；
/// - `work_db_checksum_patched`: 是否只修正了副本迁移校验和；
/// - `started_at`: 测量开始的 UTC 时间。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScaleConditions {
    pub app_version: String,
    pub os: String,
    pub arch: String,
    pub cpu_cores: Option<usize>,
    pub total_memory_bytes: Option<u64>,
    pub cold_definition: String,
    pub warm_definition: String,
    pub config_sha256: Option<String>,
    pub config_override: bool,
    pub refresh_interval_seconds: u32,
    pub injection_budget_enabled: bool,
    pub memory_layer_budget_chars: usize,
    pub decay_enabled: bool,
    pub enable_vector: bool,
    pub embedding_model_id_present: bool,
    pub embedding_model_path_present: bool,
    pub embedding_model_file: Option<String>,
    pub embedding_dim_min: Option<i64>,
    pub embedding_dim_max: Option<i64>,
    pub source_schema_version: Option<i64>,
    pub work_db_mode: String,
    pub work_db_normalized: bool,
    pub work_db_checksum_patched: bool,
    pub started_at: String,
    pub query_count: usize,
}

/// 数据库规模条件。
///
/// 字段约定:
/// - `bytes` / `sha256`: 源库主文件字节数与内容哈希（不含 WAL）；
/// - `messages` / `l1` / `events` / `utt` / `vectors` / `personas`: 各表行数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScaleDbStats {
    pub bytes: u64,
    pub sha256: String,
    pub messages: i64,
    pub l1: i64,
    pub events: i64,
    pub utt: i64,
    pub vectors: i64,
    pub personas: i64,
}

/// 向量规模条件。
///
/// 字段约定:
/// - `dim_min` / `dim_max`: 库内向量维度范围，无向量时为 `None`；
/// - `theory_bytes`: `SUM(dim * 4)`，按 float32 计算，省略行与 BLOB 头开销。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScaleVectorStats {
    pub dim_min: Option<i64>,
    pub dim_max: Option<i64>,
    pub theory_bytes: i64,
}

/// 单次测量的原始数值。
///
/// 字段约定:
/// - `open_ms`: 每次冷跑的新引擎装配耗时；
/// - `cold_first_recall_ms`: 每次冷跑首次召回的墙钟耗时（索引未加载，走存储直读回退）；
/// - `rss_before_build` / `rss_peak_build` / `rss_after_build`: 构建前、构建期峰值、构建后工作集；
/// - `index_build_ms`: 强制全量重建的墙钟耗时；
/// - `post_build_first_recall_ms`: 构建完成后第一次召回耗时；
/// - `warm_recall_p50_ms` / `warm_recall_p95_ms`: 热召回的分位数；
/// - `stamp_p50_ms` / `stamp_p95_ms`: `ensure_index_loaded` 已加载路径的分位数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScaleMeasure {
    pub open_ms: Vec<u64>,
    pub cold_first_recall_ms: Vec<u64>,
    pub rss_before_build: Option<u64>,
    pub rss_peak_build: Option<u64>,
    pub rss_after_build: Option<u64>,
    pub index_build_ms: u64,
    pub post_build_first_recall_ms: u64,
    pub warm_recall_p50_ms: u64,
    pub warm_recall_p95_ms: u64,
    pub stamp_p50_ms: u64,
    pub stamp_p95_ms: u64,
    /// `warm_runs` 次语料戳检查的单次平均耗时（微秒，整除截断）。
    pub stamp_avg_us: u64,
}

/// 单个档位的测量结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScaleTarget {
    pub label: String,
    pub db: ScaleDbStats,
    pub vector: ScaleVectorStats,
    pub measure: ScaleMeasure,
}

/// 一次规模测量的完整产物。
///
/// 字段约定:
/// - `kind` / `schema_version`: 产物标识与结构版本；
/// - `generated_at`: 产物生成时间（UTC ISO-8601）；
/// - `conditions`: 同机对照的输入条件；
/// - `target`: 档位测量结果；
/// - `dir`: 产物目录（不序列化，仅用于摘要与落盘）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScaleReport {
    pub kind: String,
    pub schema_version: u32,
    pub generated_at: String,
    pub conditions: ScaleConditions,
    pub target: ScaleTarget,
    #[serde(skip)]
    pub dir: PathBuf,
}

impl ScaleReport {
    /// 产物目录。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 终端单行摘要：档位、各表条数、构建耗时、峰值 RSS、语料戳 p95 与产物目录。
    pub fn summary(&self) -> String {
        let measure = &self.target.measure;
        format!(
            "scale {}: l1={} events={} utt={} vectors={} build={}ms rss_peak={} stamp_p95={}ms -> {}",
            self.target.label,
            self.target.db.l1,
            self.target.db.events,
            self.target.db.utt,
            self.target.db.vectors,
            measure.index_build_ms,
            display_bytes(measure.rss_peak_build),
            measure.stamp_p95_ms,
            self.dir.display()
        )
    }
}

// =========================================================
// 入口
// =========================================================

/// 执行规模测量。
///
/// 参数:
/// - `options`: 目标、次数、查询与输出目录。
///
/// 返回:
/// - 成功时返回完整产物，并已写入 `scale.json` 与 `scale.md`；
/// - 目标缺失、库无人格、复制失败、引擎装配 / 建索引 / 召回失败时返回结构化错误。
pub async fn run(options: ScaleOptions) -> RamariaResult<ScaleReport> {
    let started_at = chrono::Utc::now().to_rfc3339();
    validate_runs(options.cold_runs, options.warm_runs)?;

    let queries = effective_queries(options.queries);
    let target = resolve_target(&options.target, options.label.as_deref())?;
    let dir = options
        .output
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_OUTPUT_ROOT).join(&target.label));

    // 源库主文件的条件在复制前采集，避免 WAL checkpoint 改变字节数。
    let (bytes, sha256) = file_bytes_and_sha(&target.db)?;
    let config_path = resolve_config(&target.config, options.config.as_deref())?;
    let config_override = options.config.is_some();
    let config_bytes = read_optional(&config_path)?;
    let config = parse_config(config_bytes.as_deref())?;
    let config_sha256 = config_bytes.as_ref().map(|bytes| hex_digest(bytes));
    let backend = read_backend_config(&target.db).await?;

    let work = dir.join("work");
    let source_schema_version = read_schema_version(&target.db).await?;
    let work::WorkCopy {
        db: work_db,
        config: work_config,
        mode: work_db_mode,
    } = prepare_work(&target.db, &config_path, &work, source_schema_version).await?;

    let pool = probe::open_readonly(&work_db).await?;
    let counts = load_counts(&pool).await?;
    let vector = load_vector_stats(&pool).await?;
    let persona = first_persona(&pool).await?;
    pool.close().await;
    drop(pool);
    let persona =
        persona.ok_or_else(|| RamariaError::validation("目标库没有人格记录，无法执行召回测量"))?;

    let conditions = build_conditions(ConditionInputs {
        started_at,
        config_sha256,
        config: &config,
        backend: &backend,
        vector: &vector,
        source_schema_version,
        work_db_mode,
        config_override,
        query_count: queries.len(),
    });

    let (engine, open_ms, cold_first_recall_ms) = cold_phase(
        &work_db,
        &work_config,
        &persona,
        &queries,
        options.cold_runs,
    )
    .await?;
    let measure = measure_phase(
        &engine,
        &persona,
        &queries,
        options.warm_runs,
        open_ms,
        cold_first_recall_ms,
    )
    .await?;
    drop(engine);

    let report = ScaleReport {
        kind: SCALE_KIND.to_string(),
        schema_version: SCALE_SCHEMA_VERSION,
        generated_at: chrono::Utc::now().to_rfc3339(),
        conditions,
        target: ScaleTarget {
            label: target.label.clone(),
            db: ScaleDbStats {
                bytes,
                sha256,
                messages: counts.messages,
                l1: counts.l1,
                events: counts.events,
                utt: counts.utt,
                vectors: counts.vectors,
                personas: counts.personas,
            },
            vector,
            measure,
        },
        dir: dir.clone(),
    };

    std::fs::create_dir_all(&dir).map_err(|error| {
        RamariaError::io(format!("创建产物目录失败: {}", dir.display()), Some(error))
    })?;
    std::fs::write(dir.join("scale.json"), report.to_json())
        .map_err(|error| RamariaError::io("写入 scale.json 失败", Some(error)))?;
    std::fs::write(dir.join("scale.md"), report.to_markdown())
        .map_err(|error| RamariaError::io("写入 scale.md 失败", Some(error)))?;
    Ok(report)
}

/// 校验测量次数（两个阶段都至少跑一次，分位数才有定义）。
fn validate_runs(cold_runs: u32, warm_runs: u32) -> RamariaResult<()> {
    if cold_runs == 0 {
        return Err(RamariaError::validation("--cold-runs 至少为 1"));
    }
    if warm_runs == 0 {
        return Err(RamariaError::validation("--warm-runs 至少为 1"));
    }
    Ok(())
}

/// 生效查询：用户给了就用用户的，否则用缺省三条。
fn effective_queries(queries: Vec<String>) -> Vec<String> {
    if queries.is_empty() {
        DEFAULT_QUERIES
            .iter()
            .map(|query| (*query).to_string())
            .collect()
    } else {
        queries
    }
}

// =========================================================
// 条件
// =========================================================

/// 条件组装输入（避免把同源事实拆成过多位置参数）。
struct ConditionInputs<'a> {
    started_at: String,
    config_sha256: Option<String>,
    config: &'a RamariaConfig,
    backend: &'a Option<BackendConfig>,
    vector: &'a ScaleVectorStats,
    source_schema_version: Option<i64>,
    work_db_mode: WorkDbMode,
    config_override: bool,
    query_count: usize,
}

/// 组装测量条件。
fn build_conditions(input: ConditionInputs<'_>) -> ScaleConditions {
    let ConditionInputs {
        started_at,
        config_sha256,
        config,
        backend,
        vector,
        source_schema_version,
        work_db_mode,
        config_override,
        query_count,
    } = input;
    let embedding_id = backend
        .as_ref()
        .and_then(|backend| backend.embedding_model_id.as_ref())
        .filter(|value| !value.trim().is_empty());
    let embedding_path = backend
        .as_ref()
        .and_then(|backend| backend.embedding_model_path.as_ref())
        .filter(|value| !value.trim().is_empty());

    ScaleConditions {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cpu_cores: std::thread::available_parallelism()
            .ok()
            .map(std::num::NonZeroUsize::get),
        total_memory_bytes: total_memory_bytes(),
        cold_definition:
            "冷=新引擎、内存索引未加载，首次召回走存储直读 BM25 回退；文件缓存未强制清空"
                .to_string(),
        warm_definition: "热=索引构建完成后的重复召回".to_string(),
        config_sha256,
        config_override,
        refresh_interval_seconds: config.index.refresh_interval_seconds,
        injection_budget_enabled: config.injection_budget.enabled,
        memory_layer_budget_chars: config.retrieval.memory_layer_budget_chars,
        decay_enabled: config.decay.enabled,
        enable_vector: config.retrieval.enable_vector,
        embedding_model_id_present: embedding_id.is_some(),
        embedding_model_path_present: embedding_path.is_some(),
        embedding_model_file: embedding_path
            .and_then(|path| Path::new(path).file_name())
            .map(|name| name.to_string_lossy().into_owned()),
        embedding_dim_min: vector.dim_min,
        embedding_dim_max: vector.dim_max,
        source_schema_version,
        work_db_mode: work_db_mode.as_str().to_string(),
        work_db_normalized: work_db_mode.normalized(),
        work_db_checksum_patched: work_db_mode.checksum_patched(),
        started_at,
        query_count,
    }
}

/// 物理内存总量（Windows 读取安装内存；其它平台不取证）。
#[cfg(windows)]
fn total_memory_bytes() -> Option<u64> {
    use windows::Win32::System::SystemInformation::GetPhysicallyInstalledSystemMemory;

    let mut kilobytes = 0_u64;
    // safety: 输出参数指向本地栈变量；调用失败时不读取该值。
    unsafe { GetPhysicallyInstalledSystemMemory(&mut kilobytes).ok()? };
    Some(kilobytes.saturating_mul(1024))
}

/// 物理内存总量（非 Windows 不取证）。
#[cfg(not(windows))]
fn total_memory_bytes() -> Option<u64> {
    None
}
