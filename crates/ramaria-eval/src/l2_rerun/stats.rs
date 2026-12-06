//! crates/ramaria-eval/src/l2_rerun/stats.rs - 重跑取证的行数统计
//!
//! 设计特点:
//! - 只读查询：统计不写入、不 checkpoint
//! - 计数按人格过滤，与重置和级联的作用范围一致
//! - confidence 取值一次读回后用纯函数切分，门槛逻辑只有一份
//! - 纯函数（差值、零产量恢复、confidence 切分）不触碰数据库

use ramaria_core::error::{RamariaError, RamariaResult};
use serde::Serialize;
use sqlx::SqlitePool;

/// L1 / 事件计数。
///
/// 字段约定:
/// - `l1_total` / `l1_absorbed` / `l1_zero_yield`: 该人格的 L1 总数、已吸收数、未吸收数；
/// - `events` / `event_sources`: 该人格的事件数与事件来源映射数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct L2Counts {
    pub l1_total: i64,
    pub l1_absorbed: i64,
    pub l1_zero_yield: i64,
    pub events: i64,
    pub event_sources: i64,
}

/// 计数差值（`after - before`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct L2Delta {
    pub l1_total: i64,
    pub l1_absorbed: i64,
    pub l1_zero_yield: i64,
    pub events: i64,
    pub event_sources: i64,
}

impl L2Delta {
    /// 计算 after 相对 before 的差值。
    pub fn between(before: &L2Counts, after: &L2Counts) -> Self {
        Self {
            l1_total: after.l1_total - before.l1_total,
            l1_absorbed: after.l1_absorbed - before.l1_absorbed,
            l1_zero_yield: after.l1_zero_yield - before.l1_zero_yield,
            events: after.events - before.events,
            event_sources: after.event_sources - before.event_sources,
        }
    }
}

/// 事件 confidence 分布。
///
/// 字段约定:
/// - `ge_threshold`: 不低于门槛的条数；
/// - `lt_threshold`: 低于门槛的条数；
/// - `threshold`: 切分门槛（产物中可读）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ConfidenceSplit {
    pub threshold: f64,
    pub ge_threshold: i64,
    pub lt_threshold: i64,
}

/// 按门槛切分一组 confidence 值（纯函数）。
pub fn split_confidence(values: &[f64], threshold: f64) -> ConfidenceSplit {
    let ge = values.iter().filter(|value| **value >= threshold).count() as i64;
    ConfidenceSplit {
        threshold,
        ge_threshold: ge,
        lt_threshold: values.len() as i64 - ge,
    }
}

/// 统计该人格的 L1 与事件计数。
pub async fn load_counts(pool: &SqlitePool, persona_uid: &str) -> RamariaResult<L2Counts> {
    let l1_total = scalar(
        pool,
        "SELECT COUNT(*) FROM memory_l1 WHERE persona_uid = ?1",
        persona_uid,
        "统计 L1 总数失败",
    )
    .await?;
    let l1_absorbed = scalar(
        pool,
        "SELECT COUNT(*) FROM memory_l1 WHERE persona_uid = ?1 AND absorbed = 1",
        persona_uid,
        "统计已吸收 L1 失败",
    )
    .await?;
    let events = scalar(
        pool,
        "SELECT COUNT(*) FROM memory_events WHERE persona_uid = ?1",
        persona_uid,
        "统计事件数失败",
    )
    .await?;
    let event_sources = scalar(
        pool,
        "SELECT COUNT(*) FROM event_sources s \
         JOIN memory_events e ON e.id = s.event_id WHERE e.persona_uid = ?1",
        persona_uid,
        "统计事件来源数失败",
    )
    .await?;

    Ok(L2Counts {
        l1_total,
        l1_absorbed,
        l1_zero_yield: l1_total - l1_absorbed,
        events,
        event_sources,
    })
}

/// 统计该人格的画像标签数。
pub async fn load_personality_traits(pool: &SqlitePool, persona_uid: &str) -> RamariaResult<i64> {
    scalar(
        pool,
        "SELECT COUNT(*) FROM personality_traits WHERE persona_uid = ?1",
        persona_uid,
        "统计画像标签数失败",
    )
    .await
}

/// 统计与该人格事件相关的图关系数。
pub async fn load_event_relations(pool: &SqlitePool, persona_uid: &str) -> RamariaResult<i64> {
    scalar(
        pool,
        "SELECT COUNT(*) FROM event_relations r \
         WHERE r.from_id IN (SELECT id FROM memory_events WHERE persona_uid = ?1) \
            OR r.to_id IN (SELECT id FROM memory_events WHERE persona_uid = ?1)",
        persona_uid,
        "统计事件关系数失败",
    )
    .await
}

/// 读取该人格全部事件 confidence 并按门槛切分。
pub async fn load_confidence_split(
    pool: &SqlitePool,
    persona_uid: &str,
    threshold: f64,
) -> RamariaResult<ConfidenceSplit> {
    let values: Vec<f64> =
        sqlx::query_scalar("SELECT confidence FROM memory_events WHERE persona_uid = ?1")
            .bind(persona_uid)
            .fetch_all(pool)
            .await
            .map_err(|error| RamariaError::Storage {
                context: "读取事件 confidence 失败".to_string(),
                source: Some(Box::new(error)),
                trace_id: None,
            })?;
    Ok(split_confidence(&values, threshold))
}

/// 单值计数查询。
async fn scalar(
    pool: &SqlitePool,
    sql: &str,
    persona_uid: &str,
    context: &'static str,
) -> RamariaResult<i64> {
    sqlx::query_scalar(sql)
        .bind(persona_uid)
        .fetch_one(pool)
        .await
        .map_err(|error| RamariaError::Storage {
            context: context.to_string(),
            source: Some(Box::new(error)),
            trace_id: None,
        })
}
