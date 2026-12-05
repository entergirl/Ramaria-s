//! crates/ramaria-service/src/browse/search.rs - Ramaria 全库记忆搜索用例
//!
//! 设计特点:
//! - 关键词模式纯 SQL：L1 摘要、L2 事件、知识事实三表统一匹配与稳定排序
//! - 语义模式复用产品召回实现（同一份 `assemble_recall_with`），只读且不刷新访问时间
//! - 语义只覆盖 L1 / L2；知识事实走同一关键词口径补在语义结果之后（score 为空）
//! - 降级显式：嵌入 provider 缺失 / 不可用、或全库语义缺少可用索引时回退关键词并标记原因
//! - 分页钳制：单页 1..=50（缺省 20），关键词空白查询返回空页而非错误

use ramaria_core::error::{RamariaError, RamariaResult};
use ramaria_core::traits::KeywordSearchHit;
use ramaria_core::types::now_ms;
use ramaria_memory::recall::{
    RecallGates, RecallInput, RecallMemoryLayers, RecallOptions, assemble_recall_with,
};
use uuid::Uuid;

use crate::engine::Engine;
use crate::types::{
    DEFAULT_SEARCH_LIMIT, MAX_SEARCH_LIMIT, MAX_SEARCH_QUERY_CHARS, MemorySearchItem,
    MemorySearchMode, MemorySearchPage, MemorySearchRequest,
};

use super::view::normalize_persona;

// =========================================================
// 常量
// =========================================================

/// 语义候选的 L1 / L2 检索条数（显式值优先于配置的自动估算）。
const SEMANTIC_LAYER_TOP_K: u32 = 50;

/// 语义候选总上限（融合与截断后的结构化条目数）。
const SEMANTIC_CANDIDATE_CAP: u32 = 100;

/// 语义不可用的降级标记。
const SEMANTIC_UNAVAILABLE: &str = "semantic_unavailable";

// =========================================================
// 用例入口
// =========================================================

/// 全库记忆搜索。
///
/// 流程:
/// 1. 归一化查询（去首尾空白、长度校验）与人格（空串视为全库）；
/// 2. 空白查询返回空页（不报错）；
/// 3. 关键词模式走三表 SQL；语义模式走产品召回实现，不可用时回退关键词。
///
/// 参数:
/// - `engine`: 服务层引擎。
/// - `req`: 搜索请求（查询 / 人格 / 模式 / 分页）。
///
/// 返回:
/// - 命中页；`mode` 为实际执行模式，语义回退时 `degraded` 标记原因。
pub(crate) async fn search_memories(
    engine: &Engine,
    req: MemorySearchRequest,
) -> RamariaResult<MemorySearchPage> {
    let query = req.query.trim().to_string();
    if query.chars().count() > MAX_SEARCH_QUERY_CHARS {
        return Err(RamariaError::validation(format!(
            "搜索关键词最多 {MAX_SEARCH_QUERY_CHARS} 字"
        )));
    }

    let persona = normalize_persona(req.persona.as_deref());
    let limit = normalize_limit(req.limit);
    let offset = req.offset as usize;

    if query.is_empty() {
        return Ok(MemorySearchPage {
            items: Vec::new(),
            total: 0,
            has_more: false,
            mode: req.mode,
            degraded: None,
        });
    }

    match req.mode {
        MemorySearchMode::Keyword => {
            keyword_page(engine, &query, persona.as_deref(), limit, offset, None).await
        }
        MemorySearchMode::Semantic => {
            semantic_page(engine, &query, persona.as_deref(), limit, offset).await
        }
    }
}

// =========================================================
// 关键词模式
// =========================================================

/// 关键词模式：三表 SQL 搜索 + 精确总数分页。
async fn keyword_page(
    engine: &Engine,
    query: &str,
    persona: Option<&str>,
    limit: u32,
    offset: usize,
    degraded: Option<String>,
) -> RamariaResult<MemorySearchPage> {
    let (rows, total) = engine
        .storage_ref()
        .keyword_search_memories(query, persona, i64::from(limit), offset as i64)
        .await?;
    let items = hit_items(rows);
    Ok(MemorySearchPage {
        has_more: offset + items.len() < total,
        items,
        total,
        mode: MemorySearchMode::Keyword,
        degraded,
    })
}

// =========================================================
// 语义模式
// =========================================================

/// 语义模式：产品召回同源检索 L1 / L2，尾部补充关键词事实。
///
/// 降级条件:
/// - 嵌入 provider 缺失或 `is_available()` 为 false；
/// - 索引未加载且未指定人格（单人格降级检索器无法覆盖全库）。
async fn semantic_page(
    engine: &Engine,
    query: &str,
    persona: Option<&str>,
    limit: u32,
    offset: usize,
) -> RamariaResult<MemorySearchPage> {
    let embedding = engine.embedding_ref();
    if !embedding.as_deref().is_some_and(|p| p.is_available()) {
        return keyword_page(
            engine,
            query,
            persona,
            limit,
            offset,
            Some(SEMANTIC_UNAVAILABLE.to_string()),
        )
        .await;
    }

    // 索引准备与产品召回同源：已加载走懒加载 / 代次刷新，未加载用存储直读 BM25 降级。
    let slot = engine.retriever_slot();
    let fallback = if engine.is_retriever_loaded() {
        if let Err(e) = engine.ensure_index_loaded().await {
            tracing::warn!(error = %e, "索引加载失败，语义搜索继续（可能无记忆命中）");
        }
        None
    } else {
        match persona {
            Some(uid) => crate::index::fallback::bm25_only_retriever(engine, uid).await,
            None => {
                return keyword_page(
                    engine,
                    query,
                    persona,
                    limit,
                    offset,
                    Some(SEMANTIC_UNAVAILABLE.to_string()),
                )
                .await;
            }
        }
    };
    let retriever = match fallback.as_ref() {
        Some(retriever) => crate::index::fallback::RecallRetriever::Fallback(retriever),
        None => crate::index::fallback::RecallRetriever::Slot(&slot),
    };

    // 显式条数优先：语义候选放大到两层各 50、总计 100，不受产品配置的低配额限制。
    let config = engine.config();
    let mut retrieval = config.retrieval.clone();
    retrieval.l1_retrieve_top_k = SEMANTIC_LAYER_TOP_K;
    retrieval.l2_retrieve_top_k = SEMANTIC_LAYER_TOP_K;
    retrieval.rag_max_memories = SEMANTIC_CANDIDATE_CAP;

    let keyword_mirror = engine.keyword_mirror();
    let storage = engine.storage_ref();
    let persona_kind = match persona {
        Some(uid) => crate::recall::resolve_persona_kind(storage.as_ref(), uid).await,
        None => None,
    };

    let output = assemble_recall_with(
        RecallInput {
            retriever: &retriever,
            keyword_mirror: &*keyword_mirror,
            storage: storage.as_ref(),
            embedding: embedding.as_deref(),
            query,
            persona_uid: persona,
            persona_kind,
            retrieval: &retrieval,
            decay: &config.decay,
            utt: &config.utt,
            gates: RecallGates {
                memory_rag: true,
                utt: false,
            },
            memory_layers: RecallMemoryLayers { l1: true, l2: true },
            now_ms: now_ms(),
            as_of_ms: None,
        },
        RecallOptions {
            trace: None,
            // 只读验收点：搜索不刷新 L1 访问时间
            touch: false,
            utt_chunk_chars: None,
        },
    )
    .await;

    let mut semantic_items: Vec<MemorySearchItem> = Vec::with_capacity(output.hits.len());
    for hit in output.hits {
        let Some((kind, id)) = split_hit_id(&hit.layer, &hit.id) else {
            continue;
        };
        let (title, persona_uid) = match kind {
            "l1" => match l1_meta(engine, &id).await {
                Some(meta) => meta,
                None => continue,
            },
            "l2" => match l2_meta(engine, &id).await {
                Some(meta) => meta,
                None => continue,
            },
            _ => continue,
        };
        semantic_items.push(MemorySearchItem {
            kind: kind.to_string(),
            id,
            title,
            summary: hit.text,
            keywords: Vec::new(),
            persona_uid,
            occurred_at: hit.created_at,
            score: Some(hit.score),
        });
    }

    // 分页跨越两段：语义候选在前，知识事实在后；total 为两段命中数之和。
    let semantic_total = semantic_items.len();
    let page: Vec<MemorySearchItem> = semantic_items
        .into_iter()
        .skip(offset)
        .take(limit as usize)
        .collect();
    let semantic_page_len = page.len();
    let remaining = (limit as usize).saturating_sub(semantic_page_len);
    let mut items = page;
    let fact_total = match storage.count_keyword_facts(query, persona).await {
        Ok(total) => total,
        Err(e) => {
            tracing::warn!(error = %e, "语义搜索的事实计数失败，总数仅含语义命中");
            0
        }
    };
    if remaining > 0 && fact_total > 0 {
        let fact_offset = offset.saturating_sub(semantic_total) as i64;
        match storage
            .keyword_search_facts(query, persona, remaining as i64, fact_offset)
            .await
        {
            Ok(rows) => items.extend(hit_items(rows)),
            Err(e) => {
                tracing::warn!(error = %e, "语义搜索的事实补充查询失败，仅返回语义命中");
            }
        }
    }
    let total = semantic_total + fact_total;
    let returned = items.len();

    tracing::debug!(
        semantic = semantic_total,
        facts = fact_total,
        returned,
        offset,
        limit,
        "语义记忆搜索完成"
    );
    Ok(MemorySearchPage {
        items,
        total,
        has_more: offset + returned < total,
        mode: MemorySearchMode::Semantic,
        degraded: None,
    })
}

/// 读取 L1 命中的展示元数据（时段与归属人格）。
async fn l1_meta(engine: &Engine, id: &str) -> Option<(String, Option<String>)> {
    let Ok(l1_id) = Uuid::parse_str(id) else {
        tracing::warn!(id, "语义搜索命中 L1 id 解析失败，跳过");
        return None;
    };
    match engine.storage_ref().get_memory_l1(l1_id).await {
        Ok(Some(l1)) => Some((l1.time_period.unwrap_or_default(), l1.persona_uid)),
        Ok(None) => {
            tracing::warn!(%l1_id, "语义搜索命中的 L1 已不存在，跳过");
            None
        }
        Err(e) => {
            tracing::warn!(%l1_id, error = %e, "语义搜索读取 L1 失败，跳过");
            None
        }
    }
}

/// 读取 L2 命中的展示元数据（事件标题与归属人格）。
async fn l2_meta(engine: &Engine, id: &str) -> Option<(String, Option<String>)> {
    let Ok(event_id) = id.parse::<i64>() else {
        tracing::warn!(id, "语义搜索命中 L2 id 解析失败，跳过");
        return None;
    };
    match engine.storage_ref().get_event(event_id).await {
        Ok(Some(event)) => Some((event.title, Some(event.persona_uid))),
        Ok(None) => {
            tracing::warn!(event_id, "语义搜索命中的 L2 事件已不存在，跳过");
            None
        }
        Err(e) => {
            tracing::warn!(event_id, error = %e, "语义搜索读取 L2 失败，跳过");
            None
        }
    }
}

// =========================================================
// 辅助
// =========================================================

/// 归一化单页条数：0 取缺省，超上限收敛。
fn normalize_limit(limit: u32) -> u32 {
    if limit == 0 {
        DEFAULT_SEARCH_LIMIT
    } else {
        limit.min(MAX_SEARCH_LIMIT)
    }
}

/// 命中行 → 统一搜索条目（关键词拆分、无分数）。
fn hit_items(rows: Vec<KeywordSearchHit>) -> Vec<MemorySearchItem> {
    rows.into_iter()
        .map(|r| MemorySearchItem {
            kind: r.kind,
            id: r.id,
            title: r.title,
            summary: r.summary,
            keywords: split_keywords(r.keywords.as_deref()),
            persona_uid: r.persona_uid,
            occurred_at: r.occurred_at,
            score: None,
        })
        .collect()
}

/// 拆分逗号分隔的关键词（空串与纯空白丢弃）。
fn split_keywords(raw: Option<&str>) -> Vec<String> {
    raw.map(|text| {
        text.split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default()
}

/// 召回文档标识（`L1:{uuid}` / `L2:{id}`）→ 来源与裸主键。
fn split_hit_id(layer: &str, raw: &str) -> Option<(&'static str, String)> {
    match layer {
        "l1" => raw.strip_prefix("L1:").map(|id| ("l1", id.to_string())),
        "l2" => raw.strip_prefix("L2:").map(|id| ("l2", id.to_string())),
        _ => None,
    }
}

// =========================================================
// 单元测试
// =========================================================

#[cfg(test)]
mod tests;
