//! crates/ramaria-eval/src/run/workspace.rs - Ramaria 评测条件工作区模块
//!
//! 设计特点:
//! - 工作区自包含：运行根、工作库与条件快照都落在同一目录树下
//! - 工作库按需复制：首次从基线拷贝，后续直接复用，供断点续跑
//! - 条件快照以基线配置为基底，只覆盖路径、通道、调度与注入预算相关项
//! - 严格模式按条件隔离一份库，默认模式每个档位一个工作库
//! - 快照先写临时文件再改名，中断不会留下半份配置

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ramaria_core::config::RamariaConfig;
use ramaria_core::error::{RamariaError, RamariaResult};
use ramaria_service::{Engine, EngineOptions};

use crate::assembly;
use crate::sandbox::backend::{
    BackendReport, SandboxBackendChoice, SandboxModelKind, apply_backend, resolve_backend,
};

use super::matrix::{AnswerModelKind, Condition, Pipeline};

#[cfg(test)]
mod tests;

/// 运行状态文件名（运行器写入）。
pub const RUN_FILE: &str = "run.json";

/// 逐题产物文件名（运行器写入）。
pub const ITEMS_FILE: &str = "items.jsonl";

/// 工作目录名。
pub const WORK_DIR: &str = "work";

/// 记忆条数上限：预算轴只受字符预算约束。
const RAG_MAX_MEMORIES: u32 = 20;

// =========================================================
// 基线产物
// =========================================================

/// 一个档位的三条产物路径。
///
/// 字段约定:
/// - `dir`: 档位产物目录；
/// - `db`: 基线库；
/// - `config`: 基线配置快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineProduct {
    pub dir: PathBuf,
    pub db: PathBuf,
    pub config: PathBuf,
}

impl BaselineProduct {
    /// 按档位目录推导库与配置路径。
    pub fn from_dir(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let db = dir.join(assembly::EVAL_DB_FILE);
        let config = dir.join(assembly::EVAL_CONFIG_FILE);
        Self { dir, db, config }
    }
}

// =========================================================
// 工作区
// =========================================================

/// 一次运行的目录工作区。
///
/// 字段约定:
/// - `root`: 运行根（调用方给定），`run.json` 与 `items.jsonl` 后续落在根下。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunWorkspace {
    root: PathBuf,
}

impl RunWorkspace {
    /// 创建运行根与工作目录；已存在时保留，供续跑复用。
    ///
    /// 参数:
    /// - `root`: 运行根目录。
    pub fn new(root: impl Into<PathBuf>) -> RamariaResult<Self> {
        let root = root.into();
        let work = root.join(WORK_DIR);
        std::fs::create_dir_all(&work).map_err(|error| {
            RamariaError::io(format!("创建工作区失败: {}", work.display()), Some(error))
        })?;
        Ok(Self { root })
    }

    /// 运行根。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 条件使用的数据库路径。
    ///
    /// 参数:
    /// - `condition`: 运行条件；
    /// - `strict`: 是否按条件隔离。
    ///
    /// 返回:
    /// - 默认：`<root>/work/{tier}/ramaria.db`（档位标识的 `/` 替换为 `_`），
    ///   同档条件共享工作库、索引缓存与向量目录，不同档不共享；
    /// - 严格：`<root>/work/{slug}/ramaria.db`（完整条件标识的 `/` 替换为 `_`）。
    pub fn work_db(&self, condition: &Condition, strict: bool) -> PathBuf {
        let work = self.root.join(WORK_DIR);
        if strict {
            work.join(condition_slug(condition))
                .join(assembly::EVAL_DB_FILE)
        } else {
            work.join(tier_slug(&condition.tier))
                .join(assembly::EVAL_DB_FILE)
        }
    }

    /// 准备工作库：目标不存在才从基线复制，已存在直接复用。
    ///
    /// 参数:
    /// - `condition`: 运行条件；
    /// - `strict`: 是否按条件隔离；
    /// - `baseline_db`: 基线库路径。
    ///
    /// 返回:
    /// - 成功时返回工作库路径；
    /// - 目录创建或复制失败返回 `Io`（文案含源与目标路径）。
    ///
    /// 说明: 复用只在同档内成立；换档即换路径，不会读到别档的库。
    pub fn prepare_work_db(
        &self,
        condition: &Condition,
        strict: bool,
        baseline_db: &Path,
    ) -> RamariaResult<PathBuf> {
        let target = self.work_db(condition, strict);
        if target.exists() {
            return Ok(target);
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                RamariaError::io(
                    format!("创建工作库目录失败: {}", parent.display()),
                    Some(error),
                )
            })?;
        }
        std::fs::copy(baseline_db, &target).map_err(|error| {
            RamariaError::io(
                format!(
                    "复制基线库失败: {} -> {}",
                    baseline_db.display(),
                    target.display()
                ),
                Some(error),
            )
        })?;
        Ok(target)
    }

    /// 为条件装配引擎。
    ///
    /// 参数:
    /// - `condition`: 运行条件（管线、预算、答题模型）；
    /// - `strict`: 是否按条件隔离工作库；
    /// - `baseline`: 基线档位产物路径；
    /// - `config_overrides`: 矩阵声明的点分路径覆盖，在固定条件覆盖之后应用。
    ///
    /// 返回:
    /// - 成功时返回已应用答题模型的引擎、后端应用报告（来源 / 模型 / 连通性），
    ///   以及基线库后端配置里的向量模型目录（空值或读取失败为 `None`）；
    /// - 库复制、配置解析、覆盖应用或引擎装配失败返回对应错误。
    ///
    /// 说明:
    /// - 配置以基线快照为基底（携带真实的检索 / 衰减 / 嵌入配置），只覆盖
    ///   路径、通道、主动对话、记忆条数上限与 utt 开关；
    /// - 矩阵覆盖最后应用，可把固定值改回调参目标；
    /// - 条件快照写在工作库目录，不写回基线目录；
    /// - 答题模型独立应用，嵌入路径沿用基线库 backend_config：读取在
    ///   `apply_backend` 之前，独立配置不会清掉基线库的向量路径；
    /// - 后端降级只记日志与报告，不中止条件运行。
    pub async fn open_condition_engine(
        &self,
        condition: &Condition,
        strict: bool,
        baseline: &BaselineProduct,
        config_overrides: &BTreeMap<String, toml::Value>,
    ) -> RamariaResult<(Engine, BackendReport, Option<String>)> {
        let db_path = self.prepare_work_db(condition, strict, &baseline.db)?;
        let work_dir = db_path.parent().ok_or_else(|| {
            RamariaError::validation(format!("工作库缺少父目录: {}", db_path.display()))
        })?;

        let mut config = read_baseline_config(&baseline.config)?;
        apply_condition_overrides(&mut config, work_dir, condition);
        apply_config_overrides(&mut config, config_overrides)?;
        let snapshot = write_condition_config(work_dir, &config)?;

        let engine =
            Engine::open_with(EngineOptions::new(db_path.as_path()).with_config_path(&snapshot))
                .await?;

        let embedding_model_path = match engine.backend_config().await {
            Ok(Some(backend)) => backend
                .embedding_model_path
                .as_deref()
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(str::to_string),
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(
                    condition = %condition.id,
                    error = %error,
                    "读取基线后端配置失败，嵌入路径按缺失处理"
                );
                None
            }
        };

        let answer = &condition.answer_model;
        let choice = SandboxBackendChoice::Independent {
            kind: match answer.kind {
                AnswerModelKind::Local => SandboxModelKind::Local,
                AnswerModelKind::Cloud => SandboxModelKind::Cloud,
            },
            base_url: answer.base_url.clone(),
            model_id: answer.model.clone(),
            embedding_model_path: embedding_model_path.as_ref().map(PathBuf::from),
        };
        let resolved = resolve_backend(&choice, None).await?;
        let (report, warnings) = apply_backend(&engine, resolved).await;
        for warning in warnings {
            tracing::warn!(condition = %condition.id, warning = %warning, "评测条件后端降级");
        }
        tracing::debug!(
            condition = %condition.id,
            model = %report.model,
            "评测条件后端已应用"
        );
        Ok((engine, report, embedding_model_path))
    }
}

/// 条件标识转目录名：分隔符 `/` 替换为 `_`。
fn condition_slug(condition: &Condition) -> String {
    condition.id.replace('/', "_")
}

/// 档位标识转目录名：分隔符 `/` 替换为 `_`。
pub(crate) fn tier_slug(tier: &str) -> String {
    tier.replace('/', "_")
}

// =========================================================
// 配置快照
// =========================================================

/// 读取基线配置快照。
fn read_baseline_config(path: &Path) -> RamariaResult<RamariaConfig> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        RamariaError::io(format!("读取基线配置失败: {}", path.display()), Some(error))
    })?;
    toml::from_str(&text).map_err(|error| RamariaError::Config {
        context: format!("解析基线配置失败: {}", path.display()),
        source: Some(Box::new(error)),
        trace_id: None,
    })
}

/// 覆盖条件级配置项。
///
/// 说明:
/// - 路径全部指向工作库所在目录，与评测装配的"库所在目录即数据根"一致；
/// - 通道与主动对话关闭，评测进程不外发消息；
/// - 记忆条数上限放开到 20，让字符预算成为唯一瓶颈；
/// - utt 通道保持开启，flat-rag 需要它，其余条件由注入掩码控闸门；
/// - flat-rag 的 utt 上限取条件预算（chunk 长度取该预算的一半），
///   否则长块在整块语义下会整块放不下，该条件退化为空注入。
fn apply_condition_overrides(config: &mut RamariaConfig, work_dir: &Path, condition: &Condition) {
    let data_dir = work_dir.to_string_lossy().into_owned();
    config.paths.data_dir = data_dir.clone();
    config.paths.config_dir = data_dir;
    config.paths.log_dir = work_dir.join("logs").to_string_lossy().into_owned();
    config.paths.vector_index_dir = work_dir.join("vectors").to_string_lossy().into_owned();

    config.channel.enabled = false;
    config.channel.qq_enabled = false;
    config.channel.telegram_enabled = false;
    config.channel.proactive_delivery_enabled = false;
    config.proactive.enabled = false;

    config.retrieval.rag_max_memories = RAG_MAX_MEMORIES;
    // 检索候选池与条数上限同宽：预算轴由 max_chars 覆盖脉络层预算决定，避免 top_k 先截断。
    config.retrieval.l1_retrieve_top_k = RAG_MAX_MEMORIES;
    config.retrieval.l2_retrieve_top_k = RAG_MAX_MEMORIES;
    config.utt.retrieve_top_k = RAG_MAX_MEMORIES;
    config.utt.enabled = true;
    if condition.pipeline == Pipeline::FlatRag {
        config.utt.max_block_chars = condition.budget_chars;
    }
}

/// 按矩阵声明的点分路径覆盖配置。
///
/// 参数:
/// - `config`: 已应用固定条件覆盖的配置；
/// - `overrides`: 路径 → 值；路径必须指向基线配置中已存在的叶子键。
///
/// 返回:
/// - 成功时配置原地替换为覆盖后的结果；空覆盖表不改变配置；
/// - 路径不存在、路径不是表、类型不匹配返回 `Validation`，文案带路径与原因。
///
/// 说明:
/// - 逐条覆盖并反序列化，错误可归因到具体路径；
/// - 不做类型强转：字符串给数字字段会按反序列化错误拒绝。
fn apply_config_overrides(
    config: &mut RamariaConfig,
    overrides: &BTreeMap<String, toml::Value>,
) -> RamariaResult<()> {
    for (path, value) in overrides {
        let mut root = toml::Value::try_from(&*config).map_err(|error| RamariaError::Config {
            context: format!("序列化配置用于覆盖失败: {path}"),
            source: Some(Box::new(error)),
            trace_id: None,
        })?;
        set_override_path(&mut root, path, value.clone())?;
        let parsed: RamariaConfig = root.try_into().map_err(|error| {
            RamariaError::validation(format!("配置覆盖无法应用: {path}: {error}"))
        })?;
        *config = parsed;
    }
    Ok(())
}

/// 在 TOML 根表内按点分路径替换一个已有叶子键。
fn set_override_path(root: &mut toml::Value, path: &str, value: toml::Value) -> RamariaResult<()> {
    let segments: Vec<&str> = path.split('.').collect();
    let mut current = root
        .as_table_mut()
        .ok_or_else(|| RamariaError::validation(format!("配置覆盖根不是表: {path}")))?;
    for (index, segment) in segments.iter().enumerate() {
        if index + 1 == segments.len() {
            if !current.contains_key(*segment) {
                return Err(RamariaError::validation(format!(
                    "配置覆盖路径不存在: {path}"
                )));
            }
            current.insert((*segment).to_string(), value);
            return Ok(());
        }
        let next = current
            .get_mut(*segment)
            .ok_or_else(|| RamariaError::validation(format!("配置覆盖路径不存在: {path}")))?;
        current = next
            .as_table_mut()
            .ok_or_else(|| RamariaError::validation(format!("配置覆盖路径不是表: {path}")))?;
    }
    Err(RamariaError::validation(format!(
        "配置覆盖路径非法: {path}"
    )))
}

/// 写出条件配置快照（先临时文件再改名）。
fn write_condition_config(dir: &Path, config: &RamariaConfig) -> RamariaResult<PathBuf> {
    let text = toml::to_string_pretty(config).map_err(|error| RamariaError::Config {
        context: "序列化条件配置快照失败".to_string(),
        source: Some(Box::new(error)),
        trace_id: None,
    })?;
    let path = dir.join(assembly::EVAL_CONFIG_FILE);
    let temp = dir.join(format!("{}.tmp", assembly::EVAL_CONFIG_FILE));
    std::fs::write(&temp, text).map_err(|error| {
        RamariaError::io(
            format!("写入条件配置临时文件失败: {}", temp.display()),
            Some(error),
        )
    })?;
    std::fs::rename(&temp, &path).map_err(|error| {
        let _ = std::fs::remove_file(&temp);
        RamariaError::io(
            format!("替换条件配置快照失败: {}", path.display()),
            Some(error),
        )
    })?;
    Ok(path)
}
