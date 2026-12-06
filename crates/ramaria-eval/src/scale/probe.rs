//! crates/ramaria-eval/src/scale/probe.rs - 规模测量的只读统计
//!
//! 设计特点:
//! - 只读连接查询工作副本，不产生写入或 checkpoint
//! - 行数按表名逐条统计，便于定位缺表
//! - 向量只统计条数、维度范围与 `SUM(dim * 4)`，不读取 BLOB 内容
//! - 后端配置只解析嵌入模型字段，失败按缺省处理

use std::path::Path;

use ramaria_core::error::{RamariaError, RamariaResult};
use ramaria_core::types::BackendConfig;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use super::ScaleVectorStats;

/// 以只读方式打开库（查询副本，不产生写入）。
pub(crate) async fn open_readonly(db: &Path) -> RamariaResult<SqlitePool> {
    let options = SqliteConnectOptions::new().filename(db).read_only(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .map_err(|error| RamariaError::Storage {
            context: "打开测量副本失败".to_string(),
            source: Some(Box::new(error)),
            trace_id: None,
        })
}

/// 各表行数。
pub(crate) struct DbCounts {
    pub(super) messages: i64,
    pub(super) l1: i64,
    pub(super) events: i64,
    pub(super) utt: i64,
    pub(super) vectors: i64,
    pub(super) personas: i64,
}

/// 统计各表行数。
pub(crate) async fn load_counts(pool: &SqlitePool) -> RamariaResult<DbCounts> {
    let count = |table: &'static str| async move {
        sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(pool)
            .await
            .map_err(|error| RamariaError::Storage {
                context: format!("统计 {table} 行数失败"),
                source: Some(Box::new(error)),
                trace_id: None,
            })
    };

    Ok(DbCounts {
        messages: count("messages").await?,
        l1: count("memory_l1").await?,
        events: count("memory_events").await?,
        utt: count("utt_blocks").await?,
        vectors: count("memory_vectors").await?,
        personas: count("personas").await?,
    })
}

/// 统计向量维度范围与理论字节数。
pub(crate) async fn load_vector_stats(pool: &SqlitePool) -> RamariaResult<ScaleVectorStats> {
    let (count, theory, min, max): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(dim * 4), 0), COALESCE(MIN(dim), 0), COALESCE(MAX(dim), 0) \
         FROM memory_vectors",
    )
    .fetch_one(pool)
    .await
    .map_err(|error| RamariaError::Storage {
        context: "统计向量规模失败".to_string(),
        source: Some(Box::new(error)),
        trace_id: None,
    })?;

    Ok(ScaleVectorStats {
        dim_min: (count > 0).then_some(min),
        dim_max: (count > 0).then_some(max),
        theory_bytes: theory,
    })
}

/// 取库内第一个 persona uid（按自增 id 升序）。
pub(crate) async fn first_persona(pool: &SqlitePool) -> RamariaResult<Option<String>> {
    sqlx::query_scalar::<_, String>("SELECT uid FROM personas ORDER BY id ASC LIMIT 1")
        .fetch_optional(pool)
        .await
        .map_err(|error| RamariaError::Storage {
            context: "读取人格失败".to_string(),
            source: Some(Box::new(error)),
            trace_id: None,
        })
}

/// 从源库读取后端配置（仅用于嵌入模型条件）。
pub(crate) async fn read_backend_config(db: &Path) -> RamariaResult<Option<BackendConfig>> {
    let pool = open_readonly(db).await?;
    let result = sqlx::query_scalar::<_, String>("SELECT data FROM backend_config WHERE id = 1")
        .fetch_optional(&pool)
        .await;
    pool.close().await;
    drop(pool);

    let data = result.map_err(|error| RamariaError::Storage {
        context: "读取后端配置失败".to_string(),
        source: Some(Box::new(error)),
        trace_id: None,
    })?;
    Ok(data.and_then(|text| serde_json::from_str::<BackendConfig>(&text).ok()))
}
