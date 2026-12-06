//! crates/ramaria-eval/src/l2_rerun.rs - L2 事件重跑取证
//!
//! 设计特点:
//! - 源基线只读：重置与重跑都发生在输出目录的工作副本上，不写源库
//! - 复用规模测量的目标解析、配置覆盖与工作副本准备，不复制第二份实现
//! - 重置按外键依赖顺序清理事件关系、来源与证据，并把该人格的 L1 吸收位归零
//! - 重跑只驱动服务层级联，不拼 prompt、不替换后端配置
//! - 产物只含计数、哈希、布尔与时间，不写记忆原文或人格 uid

use std::collections::HashMap;
use std::path::PathBuf;

use ramaria_core::error::{RamariaError, RamariaResult};
use ramaria_service::{CascadeUntil, Engine, EngineOptions};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::scale::probe::{first_persona, open_readonly, read_backend_config};
use crate::scale::work::{
    WorkCopy, hex_digest, parse_config, prepare_work, read_optional, read_schema_version,
    resolve_config, resolve_target,
};

pub mod report;
pub mod stats;

#[cfg(test)]
mod tests;

pub use report::L2RerunReport;

use report::{
    BatchingReport, CascadeCounts, L2After, L2Before, L2RerunConditions, ZeroYieldChange,
};
use stats::{
    L2Delta, load_confidence_split, load_counts, load_event_relations, load_personality_traits,
};

/// 产物类型标识（`l2-rerun.json` 的 `kind`）。
pub const L2_RERUN_KIND: &str = "ramaria_eval_l2_rerun";

/// 产物 schema 版本。
pub const L2_RERUN_SCHEMA_VERSION: u32 = 1;

/// 缺省输出目录。
pub const DEFAULT_L2_RERUN_OUTPUT: &str = ".eval/runs/l2-rerun";

/// L3 判据使用的 confidence 门槛（本工具只按该值切分事件分布）。
const CONFIDENCE_THRESHOLD: f64 = 0.59;

/// 缺省每批 L1 条数。
pub const DEFAULT_BATCH_SIZE: u32 = 20;

/// 重跑分批口径。
///
/// 字段约定:
/// - `L1Count`: 按固定 L1 条数切窗；
/// - `Session`: 按会话分组逐组重放。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchBy {
    L1Count,
    Session,
}

impl BatchBy {
    /// 产物中的稳定口径名。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::L1Count => "l1-count",
            Self::Session => "session",
        }
    }
}

/// 重跑选项。
///
/// 字段约定:
/// - `target`: 基线目录（读取其 `ramaria.db` 与 `config.toml`）或单库文件（配置取同目录）；
/// - `config`: 可选的配置覆盖文件，给出时替换目标目录配置；
/// - `persona`: 目标人格 uid，缺省取库内第一个 persona（按自增 id 升序）；
/// - `batch_by`: 分批口径（固定条数或按会话分组）；
/// - `batch_size`: 固定条数口径下每批 L1 条数；`0` 表示一次全量重跑；
/// - `output`: 产物目录（含工作副本），缺省 `.eval/runs/l2-rerun`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct L2RerunOptions {
    pub target: PathBuf,
    pub config: Option<PathBuf>,
    pub persona: Option<String>,
    pub batch_by: BatchBy,
    pub batch_size: u32,
    pub output: Option<PathBuf>,
}

impl Default for L2RerunOptions {
    /// 创建缺省选项（无目标，按固定条数每批 20 条，输出取缺省目录）。
    fn default() -> Self {
        Self {
            target: PathBuf::new(),
            config: None,
            persona: None,
            batch_by: BatchBy::L1Count,
            batch_size: DEFAULT_BATCH_SIZE,
            output: None,
        }
    }
}

/// 执行 L2 事件重跑取证。
///
/// 参数:
/// - `options`: 目标、配置覆盖、人格与输出目录。
///
/// 返回:
/// - 成功时返回完整产物，并已写入 `l2-rerun.json` 与 `l2-rerun.md`；
/// - 目标缺失、人格缺失、工作副本准备失败、重置或级联失败时返回结构化错误。
///
/// 说明:
/// - 源库只做只读统计；所有写入只作用于输出目录下的工作副本；
/// - 级联由服务层驱动，真实模型调用在级联内部完成，本层不构造请求。
pub async fn run(options: L2RerunOptions) -> RamariaResult<L2RerunReport> {
    let started_at = chrono::Utc::now().to_rfc3339();

    let target = resolve_target(&options.target, None)?;
    let config_path = resolve_config(&target.config, options.config.as_deref())?;
    let config_bytes = read_optional(&config_path)?;
    // 解析一次以确认覆盖配置可用；装配读取同一份文件。
    let _ = parse_config(config_bytes.as_deref())?;
    let config_sha256 = config_bytes.as_ref().map(|bytes| hex_digest(bytes));
    let source_schema_version = read_schema_version(&target.db).await?;
    let backend = read_backend_config(&target.db).await?;

    let source_pool = open_readonly(&target.db).await?;
    let persona = match options.persona.as_deref().map(str::trim) {
        Some(value) if !value.is_empty() => {
            let exists: Option<String> =
                sqlx::query_scalar("SELECT uid FROM personas WHERE uid = ?1")
                    .bind(value)
                    .fetch_optional(&source_pool)
                    .await
                    .map_err(|error| RamariaError::Storage {
                        context: "校验目标人格失败".to_string(),
                        source: Some(Box::new(error)),
                        trace_id: None,
                    })?;
            if exists.is_none() {
                return Err(RamariaError::validation("目标人格不在目标库内"));
            }
            value.to_string()
        }
        _ => first_persona(&source_pool)
            .await?
            .ok_or_else(|| RamariaError::validation("目标库没有人格记录，无法重跑事件提取"))?,
    };

    let before_counts = load_counts(&source_pool, &persona).await?;
    let before_traits = load_personality_traits(&source_pool, &persona).await?;
    let before_relations = load_event_relations(&source_pool, &persona).await?;
    source_pool.close().await;
    drop(source_pool);

    let dir = options
        .output
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_L2_RERUN_OUTPUT));
    let work = dir.join("work");
    let WorkCopy {
        db: work_db,
        config: work_config,
        mode: work_db_mode,
    } = prepare_work(&target.db, &config_path, &work, source_schema_version).await?;

    let engine =
        Engine::open_with(EngineOptions::new(work_db).with_config_path(work_config)).await?;
    apply_eval_key(&engine);

    let pool = engine
        .sqlite_pool()
        .ok_or_else(|| RamariaError::validation("工作副本连接池未附着，无法重置 L2 状态"))?;
    let (cascade, batching) = run_batches(
        &engine,
        &pool,
        &persona,
        options.batch_by,
        options.batch_size as usize,
    )
    .await?;

    let after_counts = load_counts(&pool, &persona).await?;
    let after_relations = load_event_relations(&pool, &persona).await?;
    let confidence = load_confidence_split(&pool, &persona, CONFIDENCE_THRESHOLD).await?;
    drop(pool);
    drop(engine);

    let finished_at = chrono::Utc::now().to_rfc3339();
    let notes = batch_notes(options.batch_by, options.batch_size);
    let report = L2RerunReport {
        kind: L2_RERUN_KIND.to_string(),
        schema_version: L2_RERUN_SCHEMA_VERSION,
        generated_at: finished_at.clone(),
        label: target.label.clone(),
        conditions: L2RerunConditions {
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            os: std::env::consts::OS.to_string(),
            config_sha256,
            work_db_mode: work_db_mode.as_str().to_string(),
            model_category: model_category(backend.as_ref()),
            persona_sha8: persona_sha8(&persona),
            started_at,
            finished_at,
            source_schema_version,
        },
        before: L2Before {
            counts: before_counts,
            personality_traits: before_traits,
            event_relations: before_relations,
        },
        after: L2After {
            counts: after_counts,
            event_relations: after_relations,
        },
        delta: L2Delta::between(&before_counts, &after_counts),
        zero_yield: ZeroYieldChange::between(&before_counts, &after_counts),
        confidence,
        cascade,
        batching,
        notes,
        dir: dir.clone(),
    };

    std::fs::create_dir_all(&dir).map_err(|error| {
        RamariaError::io(format!("创建产物目录失败: {}", dir.display()), Some(error))
    })?;
    std::fs::write(dir.join("l2-rerun.json"), report.to_json())
        .map_err(|error| RamariaError::io("写入 l2-rerun.json 失败", Some(error)))?;
    std::fs::write(dir.join("l2-rerun.md"), report.to_markdown())
        .map_err(|error| RamariaError::io("写入 l2-rerun.md 失败", Some(error)))?;
    Ok(report)
}

/// 一次全量模式：清空 L2 状态并把该人格的 L1 全部置为未吸收。
async fn reset_l2_state(pool: &SqlitePool, persona_uid: &str) -> RamariaResult<()> {
    clear_l2_rows(pool, persona_uid).await?;
    set_l1_absorbed_all(pool, persona_uid, false).await
}

/// 清空该人格的 L2 状态。
///
/// 说明:
/// - 删除顺序遵循外键依赖：先清证据与关系，再清来源，最后清事件；
/// - 聚类指纹记录“无产出的 L1 集合”，不清理会让重跑直接跳过这些集合；
/// - 画像标签保留（本次不重算，也不参与证据）；
/// - 整个过程在单个事务内完成，失败不留部分清理状态。
async fn clear_l2_rows(pool: &SqlitePool, persona_uid: &str) -> RamariaResult<()> {
    let mut tx = pool
        .begin()
        .await
        .map_err(storage_error("开启重置事务失败"))?;

    for sql in [
        "DELETE FROM trait_evidence WHERE event_id IN \
         (SELECT id FROM memory_events WHERE persona_uid = ?1)",
        "DELETE FROM event_relations WHERE from_id IN \
         (SELECT id FROM memory_events WHERE persona_uid = ?1) \
         OR to_id IN (SELECT id FROM memory_events WHERE persona_uid = ?1)",
        "DELETE FROM event_sources WHERE event_id IN \
         (SELECT id FROM memory_events WHERE persona_uid = ?1)",
        "DELETE FROM l2_cluster_fingerprints WHERE persona_uid = ?1",
        "DELETE FROM memory_events WHERE persona_uid = ?1",
    ] {
        sqlx::query(sql)
            .bind(persona_uid)
            .execute(&mut *tx)
            .await
            .map_err(storage_error("重置 L2 状态失败"))?;
    }

    tx.commit()
        .await
        .map_err(storage_error("提交重置事务失败"))?;
    Ok(())
}

/// 把该人格全部 L1 的吸收位设为同一个值。
async fn set_l1_absorbed_all(
    pool: &SqlitePool,
    persona_uid: &str,
    absorbed: bool,
) -> RamariaResult<()> {
    sqlx::query("UPDATE memory_l1 SET absorbed = ?2 WHERE persona_uid = ?1")
        .bind(persona_uid)
        .bind(absorbed as i64)
        .execute(pool)
        .await
        .map_err(storage_error("重置 L1 吸收状态失败"))?;
    Ok(())
}

/// 读取该人格全部 L1 id，按发生时间与 id 升序。
async fn load_l1_ids(pool: &SqlitePool, persona_uid: &str) -> RamariaResult<Vec<String>> {
    sqlx::query_scalar(
        "SELECT id FROM memory_l1 WHERE persona_uid = ?1 ORDER BY occurred_at ASC, id ASC",
    )
    .bind(persona_uid)
    .fetch_all(pool)
    .await
    .map_err(storage_error("读取目标人格 L1 失败"))
}

/// 把给定 L1 的吸收位设为未吸收。
///
/// 说明:
/// - 更新在单个事务内完成，级联不会读到“一半已切换”的吸收位；
/// - 空集合直接返回。
async fn set_l1_absorbed_ids(pool: &SqlitePool, ids: &[String]) -> RamariaResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let placeholders = ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
    let sql = format!("UPDATE memory_l1 SET absorbed = 0 WHERE id IN ({placeholders})");

    let mut tx = pool
        .begin()
        .await
        .map_err(storage_error("开启批次切换事务失败"))?;
    let mut query = sqlx::query(&sql);
    for id in ids {
        query = query.bind(id);
    }
    query
        .execute(&mut *tx)
        .await
        .map_err(storage_error("重置批次吸收状态失败"))?;
    tx.commit()
        .await
        .map_err(storage_error("提交批次切换事务失败"))?;
    Ok(())
}

/// 读取该人格的“会话 → L1”序列，按发生时间与 id 升序。
async fn load_session_rows(
    pool: &SqlitePool,
    persona_uid: &str,
) -> RamariaResult<Vec<(String, String)>> {
    sqlx::query_as(
        "SELECT session_id, id FROM memory_l1 WHERE persona_uid = ?1 \
         ORDER BY occurred_at ASC, id ASC",
    )
    .bind(persona_uid)
    .fetch_all(pool)
    .await
    .map_err(storage_error("读取目标人格会话 L1 失败"))
}

/// 按会话分组，组间顺序取组内最早 L1 的出现顺序。
fn group_by_session(rows: Vec<(String, String)>) -> Vec<Vec<String>> {
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for (session, l1_id) in rows {
        match index.get(&session) {
            Some(&position) => groups[position].push(l1_id),
            None => {
                index.insert(session, groups.len());
                groups.push(vec![l1_id]);
            }
        }
    }
    groups
}

/// 按选定口径分批驱动级联。
///
/// 参数:
/// - `batch_by`: 固定条数或按会话分组；
/// - `batch_size`: 固定条数口径下每批 L1 条数；`0` 表示一次全量。
///
/// 返回:
/// - 各批累计的级联计数；
/// - 口径、批数、最大批大小与逐批事件数。
///
/// 说明:
/// - 分批前先把全部 L1 置为已吸收，再逐批把当前窗口置为未吸收，使每轮级联只看到该窗口；
/// - 逐批事件数取级联返回的新建数，跳过（未达触发阈值）的批次记 0；
/// - 级联失败时直接返回错误，已完成批次保留在工作副本中。
async fn run_batches(
    engine: &Engine,
    pool: &SqlitePool,
    persona_uid: &str,
    batch_by: BatchBy,
    batch_size: usize,
) -> RamariaResult<(CascadeCounts, BatchingReport)> {
    match batch_by {
        BatchBy::Session => run_by_session(engine, pool, persona_uid).await,
        BatchBy::L1Count => run_by_count(engine, pool, persona_uid, batch_size).await,
    }
}

/// 一次全量或按固定条数切窗驱动级联。
async fn run_by_count(
    engine: &Engine,
    pool: &SqlitePool,
    persona_uid: &str,
    batch_size: usize,
) -> RamariaResult<(CascadeCounts, BatchingReport)> {
    if batch_size == 0 {
        reset_l2_state(pool, persona_uid).await?;
        let max_batch_l1 = load_l1_ids(pool, persona_uid).await?.len();
        let outcome = engine.cascade(persona_uid, CascadeUntil::L2).await?;
        let cascade = CascadeCounts::from_outcome(&outcome);
        return Ok((
            cascade,
            BatchingReport {
                mode: "all".to_string(),
                batch_size: None,
                batches: 1,
                max_batch_l1,
                per_batch_events: vec![outcome.l2_events],
            },
        ));
    }

    clear_l2_rows(pool, persona_uid).await?;
    set_l1_absorbed_all(pool, persona_uid, true).await?;
    let ids = load_l1_ids(pool, persona_uid).await?;
    let (batches, max_batch_l1) = chunk_plan(ids.len(), batch_size);
    let (cascade, per_batch_events) =
        cascade_windows(engine, pool, persona_uid, ids.chunks(batch_size)).await?;

    Ok((
        cascade,
        BatchingReport {
            mode: "l1-count".to_string(),
            batch_size: Some(batch_size as u32),
            batches,
            max_batch_l1,
            per_batch_events,
        },
    ))
}

/// 按会话逐组驱动级联。
async fn run_by_session(
    engine: &Engine,
    pool: &SqlitePool,
    persona_uid: &str,
) -> RamariaResult<(CascadeCounts, BatchingReport)> {
    clear_l2_rows(pool, persona_uid).await?;
    set_l1_absorbed_all(pool, persona_uid, true).await?;
    let rows = load_session_rows(pool, persona_uid).await?;
    let groups = group_by_session(rows);
    let batches = groups.len();
    let max_batch_l1 = groups.iter().map(Vec::len).max().unwrap_or(0);
    let (cascade, per_batch_events) =
        cascade_windows(engine, pool, persona_uid, groups.iter().map(Vec::as_slice)).await?;

    Ok((
        cascade,
        BatchingReport {
            mode: "session".to_string(),
            batch_size: None,
            batches,
            max_batch_l1,
            per_batch_events,
        },
    ))
}

/// 逐窗口切换吸收位并运行级联，累计计数与逐批事件数。
async fn cascade_windows<'a>(
    engine: &Engine,
    pool: &SqlitePool,
    persona_uid: &str,
    windows: impl Iterator<Item = &'a [String]>,
) -> RamariaResult<(CascadeCounts, Vec<usize>)> {
    let mut cascade = CascadeCounts {
        l1_consumed: 0,
        l2_events: 0,
        l3_traits: 0,
    };
    let mut per_batch_events = Vec::new();
    for window in windows {
        set_l1_absorbed_ids(pool, window).await?;
        let outcome = engine.cascade(persona_uid, CascadeUntil::L2).await?;
        cascade.l1_consumed += outcome.l1_consumed;
        cascade.l2_events += outcome.l2_events;
        cascade.l3_traits += outcome.l3_traits;
        per_batch_events.push(outcome.l2_events);
    }
    Ok((cascade, per_batch_events))
}

/// 计算批数与实际最大批大小。
fn chunk_plan(total: usize, batch_size: usize) -> (usize, usize) {
    if total == 0 || batch_size == 0 {
        return (0, 0);
    }
    let chunks = total.div_ceil(batch_size);
    (chunks, batch_size.min(total))
}

/// 产物说明条目；按口径补充分批/全量说明。
fn batch_notes(batch_by: BatchBy, batch_size: u32) -> Vec<String> {
    let mut notes = vec![
        "画像未重算，不参与本次证据".to_string(),
        "聚类指纹已按人格重置，避免无产出集合被跳过".to_string(),
        "LLM 响应缓存未清理".to_string(),
    ];
    let batch_note = match batch_by {
        BatchBy::Session => {
            "按会话逐组重放，对齐基线建库的 L2 触发粒度；仍不是逐次触发的字节级重放".to_string()
        }
        BatchBy::L1Count if batch_size == 0 => "一次全量重跑，不模拟在线触发粒度".to_string(),
        BatchBy::L1Count => {
            "按固定 L1 条数分批近似在线触发粒度，不是逐次触发的字节级重放".to_string()
        }
    };
    notes.push(batch_note);
    notes
}

/// 错误映射：数据库类错误统一带上下文。
fn storage_error(context: &'static str) -> impl FnOnce(sqlx::Error) -> RamariaError {
    move |error| RamariaError::Storage {
        context: context.to_string(),
        source: Some(Box::new(error)),
        trace_id: None,
    }
}

/// 若评测专用密钥存在且后端为线上模型，则在进程内热替换答题 provider。
///
/// 说明:
/// - 密钥只进内存，不落库、不写配置文件、不进日志；
/// - 本地模型不需要密钥，保持装配结果不变；
/// - 构造失败只记告警并沿用原 provider，由后续级联自行报错。
fn apply_eval_key(engine: &Engine) {
    let Some(key) = crate::eval_api_key() else {
        tracing::info!(has_eval_key = false, "重跑答题模型密钥来源");
        return;
    };
    tracing::info!(has_eval_key = true, "重跑答题模型密钥来源");

    let llm = engine.llm();
    let config = llm.config().clone();
    if !config.provider.is_online() {
        return;
    }
    match ramaria_service::eval_llm_with_key(&config, Some(key.as_str())) {
        Ok(provider) => engine.update_llm(provider),
        Err(error) => tracing::warn!(
            error = %error,
            "评测专用密钥构造答题 provider 失败，沿用原 provider"
        ),
    }
}

/// 模型类别：只写“本地模型”或“云端模型”，不回显厂商名。
fn model_category(backend: Option<&ramaria_core::types::BackendConfig>) -> String {
    match backend {
        Some(config) if config.provider.is_online() => "云端模型".to_string(),
        Some(_) => "本地模型".to_string(),
        None => "未取证".to_string(),
    }
}

/// 人格 uid 的 SHA-256 前 8 位（产物只留摘要，不留 uid 原文）。
fn persona_sha8(persona_uid: &str) -> String {
    let digest = Sha256::digest(persona_uid.as_bytes());
    format!("{:x}", digest)[..8].to_string()
}
