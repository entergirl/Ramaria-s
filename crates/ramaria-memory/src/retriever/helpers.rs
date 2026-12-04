//! crates/ramaria-memory/src/retriever/helpers.rs — 检索结果解析辅助函数
//!
//! 设计特点:
//! - 提供 BM25 文档预解析、图谱/向量 label 解析与关键词命中计数
//! - 均为纯函数，仅在父模块内（`pub(super)`）供检索编排逻辑调用
//! - 不访问 Retriever 字段，文档映射以参数注入

use crate::bm25::DocId;

// =========================================================
// 辅助函数
// =========================================================

/// BM25 文档预解析结果——在 BM25 搜索阶段一次解析，避免 RRF 融合后重复解析。
///
/// 存储 label→DocId 的映射以及关联的文档元数据，
/// 省去 `parse_doc_label` 中的 UUID 字符串解析开销。
pub(super) struct Bm25Resolved {
    pub(super) doc_id: DocId,
    pub(super) persona_uid: Option<String>,
    pub(super) share: Option<f64>,
    /// 时间基准（Unix 毫秒）——L1 为发生时间、L2 为事件开始时间
    pub(super) created_at: i64,
    pub(super) last_accessed_at: Option<i64>,
    pub(super) summary: String,
    pub(super) layer: String,
}

/// 从 BM25 搜索阶段的 DocId 直接解析文档数据（无需字符串往返）。
///
/// 返回预解析的文档数据，存储在 `Bm25Resolved` 中供 RRF 融合后直接使用。
pub(super) fn resolve_bm25_doc(
    doc_id: &DocId,
    l1_docs: &std::collections::HashMap<uuid::Uuid, super::types::L1DocView>,
    l2_docs: &std::collections::HashMap<i64, super::types::L2DocView>,
) -> Bm25Resolved {
    match doc_id {
        DocId::L1(id) => {
            if let Some(doc) = l1_docs.get(id) {
                Bm25Resolved {
                    doc_id: doc_id.clone(),
                    persona_uid: doc.persona_uid.clone(),
                    share: None,
                    created_at: doc.occurred_at,
                    last_accessed_at: doc.last_accessed_at,
                    summary: doc.summary.clone(),
                    layer: "l1".to_string(),
                }
            } else {
                // 文档已被移除，返回哨兵数据（上层会检查并跳过）
                Bm25Resolved {
                    doc_id: doc_id.clone(),
                    persona_uid: None,
                    share: None,
                    created_at: 0,
                    last_accessed_at: None,
                    summary: "[已删除]".to_string(),
                    layer: "l1".to_string(),
                }
            }
        }
        DocId::L2(id) => {
            if let Some(doc) = l2_docs.get(id) {
                Bm25Resolved {
                    doc_id: doc_id.clone(),
                    persona_uid: Some(doc.persona_uid.clone()),
                    share: Some(doc.share),
                    created_at: doc.start,
                    last_accessed_at: None, // L2 事件暂不追踪访问时间
                    summary: format!("{} — {}", doc.title, doc.summary),
                    layer: "l2".to_string(),
                }
            } else {
                Bm25Resolved {
                    doc_id: doc_id.clone(),
                    persona_uid: None,
                    share: None,
                    created_at: 0,
                    last_accessed_at: None,
                    summary: "[已删除]".to_string(),
                    layer: "l2".to_string(),
                }
            }
        }
        DocId::Graph(_) => {
            // 图谱实体不应出现在 BM25 结果中，但若出现则做防御处理
            Bm25Resolved {
                doc_id: doc_id.clone(),
                persona_uid: None,
                share: None,
                created_at: 0,
                last_accessed_at: None,
                summary: format!("[图谱实体] {}", doc_id),
                layer: "graph".to_string(),
            }
        }
    }
}

/// 从图谱通道的 "graph:{entity}" label 解析出 SearchResult 所需数据。
///
/// 图谱实体没有对应数据库记录，因此返回实体名作为摘要。
///
/// 返回: 元组 (DocId::Graph, None, None, 0, None, "[图谱实体] {name}", "graph")
#[allow(clippy::type_complexity)]
pub(super) fn parse_graph_label(
    label: &str,
) -> Option<(
    DocId,
    Option<String>,
    Option<f64>,
    i64,
    Option<i64>,
    String,
    String,
)> {
    label.strip_prefix("graph:").map(|entity| {
        // 节点名携带人格归属（`{persona}\u{1f}{title}`）：返回 persona 参与统一过滤，
        // 展示摘要只保留标题。无归属实体（旧格式 / 纯标题）persona = None。
        let (persona, title) = crate::graph_retriever::split_graph_entity_key(entity);
        (
            DocId::Graph(entity.to_string()),
            persona.map(str::to_string),
            None, // share（图谱节点不单独承载分享等级）
            0,    // created_at（图谱实体无时间戳）
            None, // last_accessed_at（图谱实体无访问时间）
            format!("[图谱实体] {title}"),
            "graph".to_string(),
        )
    })
}

/// 解析 label 的人格归属（融合前 persona 预过滤使用）。
///
/// 返回:
/// - `graph:{entity}` → 实体键携带的人格归属；旧格式 / 无人格归属为 `None`；
/// - `L1:{uuid}` / `L2:{id}` → 对应文档视图的 `persona_uid`；
/// - 未知格式或视图内不存在的文档 → `None`。
///
/// 说明:
/// - 只读取人格字段，不构造摘要，避免为每个候选重复解析展示文本；
/// - 返回 `None` 表示"无可比归属"，调用方保留该候选（与融合后过滤口径一致）。
pub(super) fn label_persona_uid(
    label: &str,
    l1_docs: &std::collections::HashMap<uuid::Uuid, super::types::L1DocView>,
    l2_docs: &std::collections::HashMap<i64, super::types::L2DocView>,
) -> Option<String> {
    if let Some(entity) = label.strip_prefix("graph:") {
        return crate::graph_retriever::split_graph_entity_key(entity)
            .0
            .map(str::to_string);
    }
    if let Some(uuid_str) = label
        .strip_prefix("L1:")
        .or_else(|| label.strip_prefix("l1:"))
    {
        let id = uuid::Uuid::parse_str(uuid_str).ok()?;
        return l1_docs.get(&id).and_then(|doc| doc.persona_uid.clone());
    }
    if let Some(id_str) = label
        .strip_prefix("L2:")
        .or_else(|| label.strip_prefix("l2:"))
    {
        let id = id_str.parse::<i64>().ok()?;
        return l2_docs.get(&id).map(|doc| doc.persona_uid.clone());
    }
    None
}

/// 从 RRF 融合结果的 label 解析出 doc_id 和文档摘要。
///
/// 仅用于向量通道产生的 L1:/L2: 格式 label（BM25 已通过 `resolve_bm25_doc` 预解析，
/// 图谱已通过 `parse_graph_label` 独立处理）。
///
/// 返回: 元组 (DocId, persona_uid, share, 时间基准, last_accessed_at, summary)
/// ——时间基准：L1 为发生时间、L2 为事件开始时间。
#[allow(clippy::type_complexity)]
pub(super) fn parse_doc_label(
    label: &str,
    l1_docs: &std::collections::HashMap<uuid::Uuid, super::types::L1DocView>,
    l2_docs: &std::collections::HashMap<i64, super::types::L2DocView>,
) -> Option<(DocId, Option<String>, Option<f64>, i64, Option<i64>, String)> {
    if let Some(uuid_str) = label
        .strip_prefix("L1:")
        .or_else(|| label.strip_prefix("l1:"))
    {
        let id = uuid::Uuid::parse_str(uuid_str).ok()?;
        let doc = l1_docs.get(&id)?;
        Some((
            DocId::L1(id),
            doc.persona_uid.clone(),
            None, // L1 无 share
            doc.occurred_at,
            doc.last_accessed_at,
            doc.summary.clone(),
        ))
    } else if let Some(id_str) = label
        .strip_prefix("L2:")
        .or_else(|| label.strip_prefix("l2:"))
    {
        let id = id_str.parse::<i64>().ok()?;
        let doc = l2_docs.get(&id)?;
        Some((
            DocId::L2(id),
            Some(doc.persona_uid.clone()),
            Some(doc.share),
            doc.start,
            None, // L2 事件暂不追踪访问时间
            format!("{} — {}", doc.title, doc.summary),
        ))
    } else {
        // 未知格式 label（不应出现，但做防御处理）
        None
    }
}

/// 解析 label 的记忆时间口径（Unix 毫秒）。
///
/// 返回:
/// - `L1:{uuid}` → 该 L1 的发生时间（`occurred_at`，读取侧已回退）；
/// - `L2:{id}` → 该事件的结束时间（`end`）；
/// - 图谱实体（`graph:{entity}`）、未知格式与视图内不存在的文档 → `None`（不参与时间过滤）。
pub(super) fn label_time_ms(
    label: &str,
    l1_docs: &std::collections::HashMap<uuid::Uuid, super::types::L1DocView>,
    l2_docs: &std::collections::HashMap<i64, super::types::L2DocView>,
) -> Option<i64> {
    if let Some(uuid_str) = label
        .strip_prefix("L1:")
        .or_else(|| label.strip_prefix("l1:"))
    {
        let id = uuid::Uuid::parse_str(uuid_str).ok()?;
        l1_docs.get(&id).map(|doc| doc.occurred_at)
    } else if let Some(id_str) = label
        .strip_prefix("L2:")
        .or_else(|| label.strip_prefix("l2:"))
    {
        let id = id_str.parse::<i64>().ok()?;
        l2_docs.get(&id).map(|doc| doc.end)
    } else {
        None
    }
}

/// 统计文档关键词字段中匹配到的查询关键词数量。
///
/// 参数:
/// - `doc_keywords`: 文档的逗号分隔关键词字符串（如 "工作, 压力, 倦怠"）。
/// - `query_keywords`: 查询关键词列表。
///
/// 返回:
/// - 精确命中的关键词数量。
pub(super) fn count_keyword_matches(
    doc_keywords: Option<&str>,
    query_keywords: &[ramaria_core::keyword::KeywordToken],
) -> usize {
    let doc_str = match doc_keywords {
        Some(s) => s,
        None => return 0,
    };

    // 解析文档关键词为去重集合，做与 KeywordToken::new() 一致的规范化（trim + 英文小写）
    let doc_kw_set: std::collections::HashSet<String> = doc_str
        .split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    if doc_kw_set.is_empty() {
        return 0;
    }

    query_keywords
        .iter()
        .filter(|qk| doc_kw_set.contains(qk.as_str()))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 图谱标签携带人格归属：解析后 persona 参与过滤，摘要只保留标题。
    #[test]
    fn parse_graph_label_returns_persona_and_display_title() {
        let label = format!(
            "graph:char-b{}一起去吃饭",
            crate::graph_retriever::GRAPH_PERSONA_SEPARATOR
        );
        let parsed = parse_graph_label(&label).expect("应解析成功");
        assert_eq!(parsed.1.as_deref(), Some("char-b"), "应回传人格归属");
        assert_eq!(parsed.5, "[图谱实体] 一起去吃饭", "摘要应剥离人格前缀");
        assert_eq!(parsed.6, "graph");
    }

    /// 旧格式（无分隔符）保持原有语义：无人格归属，摘要为完整实体名。
    #[test]
    fn parse_graph_label_supports_legacy_entity_name() {
        let parsed = parse_graph_label("graph:陶艺展").expect("应解析成功");
        assert!(parsed.1.is_none(), "旧格式不应有人格归属");
        assert_eq!(parsed.5, "[图谱实体] 陶艺展");
    }
}
