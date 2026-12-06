//! crates/ramaria-storage/src/repo/search.rs - 全库关键词搜索（L1 / L2 / 事实）
//!
//! 设计特点:
//! - 三表统一投影：L1 摘要、L2 事件、知识事实按同一列集合做关键词匹配与排序
//! - LIKE 转义：查询中的 `%` / `_` / `\` 一律按字面匹配（`LIKE ? ESCAPE '\'`）
//! - 稳定排序：时间倒序，同时间按 l1 → l2 → fact 固定序，再按 id 文本升序
//! - SQL 内分页：UNION ALL 外包一层排序后 LIMIT / OFFSET，总数由 COUNT 子查询给出
//! - 只读：不修改任何表，不刷新访问时间
//! - 人格隔离：给定 persona 时三表统一按 `persona_uid` 过滤（无主 L1 不参与）

use crate::repo::StorageResultExt;
use ramaria_core::error::RamariaResult;
use ramaria_core::traits::KeywordSearchHit;
use ramaria_core::types::ProfileField;
use sqlx::SqlitePool;

// =========================================================
// 常量
// =========================================================

/// 单页命中条数上限（防御超大搜索请求）。
const MAX_SEARCH_LIMIT: i64 = 50;

/// 三表统一投影（`{persona_filter}` 为可选的人格过滤片段）。
///
/// 列约定:
/// - `kind`: `l1` / `l2` / `fact`；
/// - `id`: 统一文本主键；
/// - `title`: L1 时段、L2 事件标题、fact 字段键（字段键在读取侧本地化）；
/// - `occurred_at`: L1 发生时间（缺失回退创建时间）、L2 开始时间、fact 创建时间。
const UNIFIED_SELECT: &str = "\
SELECT 'l1' AS kind, id AS id, COALESCE(time_period, '') AS title, summary AS summary, \
       keywords AS keywords, persona_uid AS persona_uid, \
       COALESCE(occurred_at, created_at) AS occurred_at \
  FROM memory_l1 \
 WHERE (summary LIKE ? ESCAPE '\\' OR keywords LIKE ? ESCAPE '\\'){p1} \
UNION ALL \
SELECT 'l2' AS kind, CAST(id AS TEXT) AS id, title AS title, summary AS summary, \
       keywords AS keywords, persona_uid AS persona_uid, start AS occurred_at \
  FROM memory_events \
 WHERE (title LIKE ? ESCAPE '\\' OR summary LIKE ? ESCAPE '\\' OR keywords LIKE ? ESCAPE '\\'){p2} \
UNION ALL \
SELECT 'fact' AS kind, CAST(id AS TEXT) AS id, field AS title, content AS summary, \
       keyword_hint AS keywords, persona_uid AS persona_uid, created_at AS occurred_at \
  FROM persona_facts \
 WHERE status = 'active' \
   AND (content LIKE ? ESCAPE '\\' OR keyword_hint LIKE ? ESCAPE '\\'){p3}";

/// 单表事实投影（语义搜索的知识事实尾部补充）。
const FACT_SELECT: &str = "\
SELECT 'fact' AS kind, CAST(id AS TEXT) AS id, field AS title, content AS summary, \
       keyword_hint AS keywords, persona_uid AS persona_uid, created_at AS occurred_at \
  FROM persona_facts \
 WHERE status = 'active' \
   AND (content LIKE ? ESCAPE '\\' OR keyword_hint LIKE ? ESCAPE '\\'){p}";

// =========================================================
// 行结构
// =========================================================

#[derive(sqlx::FromRow)]
struct SearchRow {
    kind: String,
    id: String,
    title: String,
    summary: String,
    keywords: Option<String>,
    persona_uid: Option<String>,
    occurred_at: i64,
}

impl SearchRow {
    fn into_hit(self) -> KeywordSearchHit {
        let title = if self.kind == "fact" {
            fact_field_label(&self.title)
        } else {
            self.title
        };
        KeywordSearchHit {
            kind: self.kind,
            id: self.id,
            title,
            summary: self.summary,
            keywords: self.keywords,
            persona_uid: self.persona_uid,
            occurred_at: self.occurred_at,
        }
    }
}

// =========================================================
// 关键词搜索（三表统一）
// =========================================================

/// 跨 L1 摘要 / L2 事件 / 知识事实的关键词搜索（分页，时间倒序）。
///
/// 参数:
/// - `query`: 搜索关键词（非空）；
/// - `persona`: 目标人格（`None` = 全库）；
/// - `limit` / `offset`: 分页（`limit` 经 1..=50 钳制，`offset` 负数按 0）。
///
/// 返回:
/// - 当前页命中行（稳定排序）与分页前总数。
pub async fn keyword_search(
    pool: &SqlitePool,
    query: &str,
    persona: Option<&str>,
    limit: i64,
    offset: i64,
) -> RamariaResult<(Vec<KeywordSearchHit>, usize)> {
    let pattern = like_pattern(query);
    let limit = limit.clamp(1, MAX_SEARCH_LIMIT);
    let offset = offset.max(0);
    let has_persona = persona.is_some();
    let select = UNIFIED_SELECT
        .replace("{p1}", persona_filter(has_persona))
        .replace("{p2}", persona_filter(has_persona))
        .replace("{p3}", persona_filter(has_persona));

    let count_sql = format!("SELECT COUNT(*) AS cnt FROM ({select}) AS hits");
    let mut count_query = sqlx::query_scalar::<_, i64>(&count_sql);
    count_query = count_query.bind(&pattern).bind(&pattern);
    if let Some(uid) = persona {
        count_query = count_query.bind(uid);
    }
    count_query = count_query.bind(&pattern).bind(&pattern).bind(&pattern);
    if let Some(uid) = persona {
        count_query = count_query.bind(uid);
    }
    count_query = count_query.bind(&pattern).bind(&pattern);
    if let Some(uid) = persona {
        count_query = count_query.bind(uid);
    }
    let total = count_query
        .fetch_one(pool)
        .await
        .storage_err("统计全库关键词搜索结果失败")?;

    let page_sql = format!(
        "SELECT kind, id, title, summary, keywords, persona_uid, occurred_at \
         FROM ({select}) AS hits \
         ORDER BY occurred_at DESC, \
           CASE kind WHEN 'l1' THEN 0 WHEN 'l2' THEN 1 ELSE 2 END ASC, \
           id ASC \
         LIMIT ? OFFSET ?"
    );
    let mut page_query = sqlx::query_as::<_, SearchRow>(&page_sql);
    page_query = page_query.bind(&pattern).bind(&pattern);
    if let Some(uid) = persona {
        page_query = page_query.bind(uid);
    }
    page_query = page_query.bind(&pattern).bind(&pattern).bind(&pattern);
    if let Some(uid) = persona {
        page_query = page_query.bind(uid);
    }
    page_query = page_query.bind(&pattern).bind(&pattern);
    if let Some(uid) = persona {
        page_query = page_query.bind(uid);
    }
    let rows = page_query
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
        .storage_err("查询全库关键词搜索结果失败")?;

    Ok((
        rows.into_iter().map(SearchRow::into_hit).collect(),
        total.max(0) as usize,
    ))
}

/// 只查知识事实的关键词命中（语义搜索的事实尾部补充）。
///
/// 口径:
/// - 匹配 `content` / `keyword_hint`，渲染时间取 `created_at`；
/// - 排序与分页口径同三表搜索（时间倒序、id 升序）。
pub async fn keyword_fact_hits(
    pool: &SqlitePool,
    query: &str,
    persona: Option<&str>,
    limit: i64,
    offset: i64,
) -> RamariaResult<Vec<KeywordSearchHit>> {
    let pattern = like_pattern(query);
    let limit = limit.clamp(1, MAX_SEARCH_LIMIT);
    let offset = offset.max(0);
    let has_persona = persona.is_some();
    let select = FACT_SELECT.replace("{p}", persona_filter(has_persona));
    let sql = format!(
        "SELECT kind, id, title, summary, keywords, persona_uid, occurred_at \
         FROM ({select}) AS hits \
         ORDER BY occurred_at DESC, id ASC \
         LIMIT ? OFFSET ?"
    );

    let mut query = sqlx::query_as::<_, SearchRow>(&sql);
    query = query.bind(&pattern).bind(&pattern);
    if let Some(uid) = persona {
        query = query.bind(uid);
    }
    let rows = query
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
        .storage_err("查询知识事实关键词命中失败")?;
    Ok(rows.into_iter().map(SearchRow::into_hit).collect())
}

/// 统计知识事实的关键词命中数（语义搜索的总数口径）。
///
/// 口径:
/// - 与 [`keyword_fact_hits`] 同一匹配条件与 persona 过滤；
/// - 只统计 `status = 'active'` 的事实。
pub async fn count_keyword_facts(
    pool: &SqlitePool,
    query: &str,
    persona: Option<&str>,
) -> RamariaResult<usize> {
    let pattern = like_pattern(query);
    let has_persona = persona.is_some();
    let select = FACT_SELECT.replace("{p}", persona_filter(has_persona));
    let sql = format!("SELECT COUNT(*) AS cnt FROM ({select}) AS hits");
    let mut count_query = sqlx::query_scalar::<_, i64>(&sql)
        .bind(&pattern)
        .bind(&pattern);
    if let Some(uid) = persona {
        count_query = count_query.bind(uid);
    }
    let total = count_query
        .fetch_one(pool)
        .await
        .storage_err("统计知识事实关键词命中失败")?;
    Ok(total.max(0) as usize)
}

// =========================================================
// 辅助
// =========================================================

/// 人格过滤片段（绑定顺序与 LIKE 参数一一对应）。
fn persona_filter(has_persona: bool) -> &'static str {
    if has_persona {
        " AND persona_uid = ?"
    } else {
        ""
    }
}

/// 把查询文本包装为 `%...%` LIKE 模式并转义 `%` / `_` / `\`。
fn like_pattern(query: &str) -> String {
    let mut pattern = String::with_capacity(query.len() + 2);
    pattern.push('%');
    for ch in query.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}

/// 事实字段键 → 中文展示名（未知键保留原文，不丢信息）。
fn fact_field_label(raw: &str) -> String {
    let field = match raw {
        "basic_info" => ProfileField::BasicInfo,
        "personal_status" => ProfileField::PersonalStatus,
        "interests" => ProfileField::Interests,
        "social" => ProfileField::Social,
        "history" => ProfileField::History,
        "recent_context" => ProfileField::RecentContext,
        "speaking_style" => ProfileField::SpeakingStyle,
        _ => return raw.to_string(),
    };
    field.label().to_string()
}

// =========================================================
// 单元测试
// =========================================================

#[cfg(test)]
mod tests;
