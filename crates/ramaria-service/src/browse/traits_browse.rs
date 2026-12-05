//! crates/ramaria-service/src/browse/traits_browse.rs - Ramaria 事件画像反查与画像历史
//!
//! 设计特点:
//! - 反查只返回生效特质：证据指向的候选 / 废弃 / 历史特质不展示，避免画像页跳转死链
//! - 反查按 `score * decay` 降序排列；事件无证据返回空列表（非错误）
//! - 历史复用存储层的时间倒序读取，按可选特质过滤后截断（total 为截断前条数）
//! - 人格必填、空白拒绝；两处均为只读用例

use std::cmp::Ordering;

use ramaria_core::error::{RamariaError, RamariaResult};
use ramaria_core::types::TraitStatus;

use crate::engine::Engine;
use crate::types::{TraitHistoryItem, TraitHistoryPage, TraitHistoryRequest, TraitReverseView};

use super::view::require_persona_uid;

// =========================================================
// 常量
// =========================================================

/// 画像历史缺省返回条数。
const DEFAULT_HISTORY_LIMIT: u32 = 200;

/// 画像历史单次返回条数上限。
const MAX_HISTORY_LIMIT: u32 = 500;

// =========================================================
// 事件 → 画像反查
// =========================================================

/// 事件关联的生效特质（反查视图）。
///
/// 参数:
/// - `engine`: 服务层引擎。
/// - `event_id`: 事件主键（须为正整数）。
///
/// 返回:
/// - 该事件支持 / 矛盾 / 中立的生效特质，按 `score * decay` 降序；
/// - 事件无证据或特质均非生效状态时返回空列表（非错误）。
pub(crate) async fn trait_reverse(
    engine: &Engine,
    event_id: i64,
) -> RamariaResult<Vec<TraitReverseView>> {
    if event_id <= 0 {
        return Err(RamariaError::validation("event_id 必须为正整数"));
    }

    let rows = engine
        .storage_ref()
        .list_evidence_by_event(event_id)
        .await?;
    let mut views: Vec<TraitReverseView> = rows
        .into_iter()
        .filter(|(_, t)| t.status == TraitStatus::Active)
        .map(|(evidence, t)| TraitReverseView {
            trait_id: t.id,
            trait_label: t.trait_label,
            layer: t.layer.as_str().to_string(),
            status: t.status.as_str().to_string(),
            confidence: t.confidence,
            direction: evidence.direction.as_str().to_string(),
            score: evidence.score,
            decay: evidence.decay,
            weight: evidence.score * evidence.decay,
        })
        .collect();
    views.sort_by(|a, b| b.weight.partial_cmp(&a.weight).unwrap_or(Ordering::Equal));

    tracing::debug!(event_id, count = views.len(), "事件画像反查完成");
    Ok(views)
}

// =========================================================
// 画像更新历史
// =========================================================

/// 画像变更历史（时间倒序，可选按特质过滤）。
///
/// 参数:
/// - `engine`: 服务层引擎。
/// - `req`: 历史请求（persona 必填；trait_id 可选；limit 缺省 200、上限 500）。
///
/// 返回:
/// - `items`（截断后的历史）与 `total`（过滤后、截断前的条数）。
pub(crate) async fn trait_history(
    engine: &Engine,
    req: TraitHistoryRequest,
) -> RamariaResult<TraitHistoryPage> {
    let uid = require_persona_uid(&req.persona)?;
    let limit = normalize_history_limit(req.limit);

    let all = engine
        .storage_ref()
        .list_trait_history_by_persona(&uid)
        .await?;
    let filtered: Vec<_> = match req.trait_id {
        Some(trait_id) => all.into_iter().filter(|h| h.trait_id == trait_id).collect(),
        None => all,
    };

    let total = filtered.len();
    let items: Vec<TraitHistoryItem> = filtered
        .into_iter()
        .take(limit)
        .map(|h| TraitHistoryItem {
            id: h.id,
            trait_id: h.trait_id,
            action: h.action.as_str().to_string(),
            layer: h.layer.as_str().to_string(),
            category: h.category,
            trait_label: h.trait_label,
            status: h.status.as_str().to_string(),
            confidence: h.confidence,
            evidence_delta: h.evidence_delta,
            created_at: h.created_at,
        })
        .collect();

    tracing::debug!(%uid, returned = items.len(), total, "画像变更历史读取完成");
    Ok(TraitHistoryPage {
        has_more: items.len() < total,
        items,
        total,
    })
}

/// 归一化历史条数：缺省 200，钳制到 1..=500。
fn normalize_history_limit(limit: Option<u32>) -> usize {
    limit
        .unwrap_or(DEFAULT_HISTORY_LIMIT)
        .clamp(1, MAX_HISTORY_LIMIT) as usize
}

// =========================================================
// 单元测试
// =========================================================

#[cfg(test)]
mod tests;
