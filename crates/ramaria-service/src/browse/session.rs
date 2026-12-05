//! crates/ramaria-service/src/browse/session.rs - Ramaria 会话浏览（列表 / 消息 / 详情）
//!
//! 设计特点:
//! - 列表聚合：开始时间倒序 + 单次消息计数 / 未读 / 最后一条可见消息聚合
//!   （聚合失败记告警并按 0 或无预览降级）；预览占位符按附件描述渲染
//! - 消息分页：全量正序（limit 为 None）或最新在前分页后翻正，单页上限 1000
//! - 图片描述注入：消息正文中的 `[图片#{hash}]` 占位符按附件描述渲染为
//!   `[图片: {描述}]`（附件查询失败 / 无描述保留原占位符）
//! - 分页钳制：列表 limit 下界 1；消息偏移负数按 0 处理；has_more 仅分页路径有效
//! - 空态语义：会话不存在返回业务校验错误（入口无需预判存在性）；无消息返回空集合

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::Arc;

use chrono::DateTime;
use ramaria_core::error::{RamariaError, RamariaResult};
use ramaria_core::traits::StorageBackend;
use ramaria_core::types::{
    Message, MessageAttachment, Session, build_render_map, replace_image_placeholders,
};
use uuid::Uuid;

use crate::engine::Engine;
use crate::types::{
    SessionBrowsePage, SessionBrowseRequest, SessionDetailView, SessionMessageView,
    SessionMessagesRequest, SessionMessagesView, SessionSummaryView,
};

use super::view::{message_view, to_datetime};

// =========================================================
// 常量
// =========================================================

/// 单页消息条数上限（防御超大分页请求）。
const MAX_MESSAGE_PAGE: i64 = 1000;

// =========================================================
// 会话浏览（列表 / 消息 / 详情）
// =========================================================

/// 会话列表浏览（按开始时间倒序，带消息计数与未读聚合）。
///
/// 流程:
/// 1. 读取全部会话并按开始时间倒序；
/// 2. 单次聚合各会话消息数（聚合失败时记告警并按 0 处理，不阻塞列表）；
/// 3. 单次聚合各会话未读数（聚合失败同样按 0 处理）；
/// 4. 单次聚合各会话最后一条可见消息，本页会话的预览正文按附件描述渲染
///    （聚合失败时所有预览按 None 处理）；
/// 5. 应用 offset 与可选 limit（`Some(0)` 按下界 1 处理）。
///
/// 参数:
/// - `engine`: 服务层引擎。
/// - `req`: 浏览请求（limit / offset）。
///
/// 返回:
/// - `items`（会话摘要）与 `total`（分页前的会话数）。
pub(crate) async fn sessions(
    engine: &Engine,
    req: SessionBrowseRequest,
) -> RamariaResult<SessionBrowsePage> {
    let storage = engine.storage_ref();
    let mut sorted = storage.list_sessions().await?;
    sorted.sort_by_key(|s| Reverse(s.started_at));

    let counts = match storage.count_messages_by_session().await {
        Ok(counts) => counts,
        Err(e) => {
            tracing::warn!(error = %e, "聚合会话消息数失败，消息数按 0 处理");
            HashMap::new()
        }
    };

    let unread_map = match storage.list_unread_counts().await {
        Ok(counts) => counts,
        Err(e) => {
            tracing::warn!(error = %e, "聚合会话未读数失败，未读数按 0 处理");
            HashMap::new()
        }
    };

    let previews = match storage.list_last_visible_messages().await {
        Ok(previews) => previews,
        Err(e) => {
            tracing::warn!(error = %e, "聚合会话最后一条可见消息失败，预览按无处理");
            HashMap::new()
        }
    };

    let total = sorted.len();
    let offset = req.offset.unwrap_or(0) as usize;
    let take = req
        .limit
        .map(|limit| limit.max(1) as usize)
        .unwrap_or(usize::MAX);

    let page: Vec<&Session> = sorted.iter().skip(offset).take(take).collect();
    let preview_messages: Vec<Message> = page
        .iter()
        .filter_map(|s| previews.get(&s.id).cloned())
        .collect();
    let render_map = load_attachment_render_map(storage.as_ref(), &preview_messages).await;

    let items: Vec<SessionSummaryView> = page
        .into_iter()
        .map(|s| {
            let message_count = counts.get(&s.id).copied().unwrap_or(0);
            let unread = unread_map.get(&s.id).copied().unwrap_or(0);
            let last_message_preview = previews
                .get(&s.id)
                .map(|message| replace_image_placeholders(&message.content, &render_map));
            SessionSummaryView {
                id: s.id,
                started_at: to_datetime(s.started_at),
                ended_at: s.ended_at.and_then(DateTime::from_timestamp_millis),
                persona_uid: s.persona_uid.clone(),
                channel: s.channel.clone(),
                external_ref: s.external_ref.clone(),
                message_count,
                unread,
                last_message_preview,
            }
        })
        .collect();

    tracing::debug!(returned = items.len(), total, "会话列表浏览完成");
    Ok(SessionBrowsePage { items, total })
}

/// 会话消息浏览（全量正序或最新在前分页后翻正）。
///
/// 语义:
/// - `limit` 为 None: 全量加载（时间正序），`has_more` 恒为 false；
/// - `limit` 为 Some: 按最新在前分页（`created_at DESC`）取页后翻正为时间正序，
///   单页条数经 [`MAX_MESSAGE_PAGE`] 钳制，偏移负数按 0 处理；`has_more` 表示
///   是否还有更早的消息未返回。
///
/// 参数:
/// - `engine`: 服务层引擎。
/// - `req`: 浏览请求（session_id / limit / offset）。
///
/// 返回:
/// - 目标会话的消息集合；会话不存在时返回 `Validation` 错误（入口无需预判存在性）。
pub(crate) async fn session_messages(
    engine: &Engine,
    req: SessionMessagesRequest,
) -> RamariaResult<SessionMessagesView> {
    let storage = engine.storage_ref();
    let sid = req.session_id;

    // 会话不存在：显式报错（先判存在性，避免对未知会话走消息查询）
    if storage.get_session(sid).await?.is_none() {
        return Err(RamariaError::validation(format!("会话不存在: {sid}")));
    }

    let (messages, total, has_more) = message_page(storage, sid, req.limit, req.offset).await?;

    tracing::debug!(
        %sid,
        returned = messages.len(),
        total,
        has_more,
        "会话消息浏览完成"
    );
    Ok(SessionMessagesView {
        session_id: sid,
        total,
        has_more,
        messages,
    })
}

/// 会话消息游标分页（加载更早的一页）。
///
/// 语义:
/// - 返回严格早于 `(before_ms, before_id)` 的一页，按时间正序返回；
/// - `before_id` 为空时只按 `created_at < before_ms` 过滤；
/// - `total` 为会话消息总数，`has_more` 表示本页之前是否还有更早消息。
///
/// 参数:
/// - `engine`: 服务层引擎。
/// - `session_id`: 目标会话。
/// - `before_ms`: 游标时间（Unix 毫秒；须为正）。
/// - `before_id`: 游标消息 id（同毫秒内的次序键）。
/// - `limit`: 本页条数（钳制到 1..=[`MAX_MESSAGE_PAGE`]）。
///
/// 返回:
/// - 目标会话的消息页；会话不存在或游标时间非法时返回 `Validation` 错误。
pub(crate) async fn session_messages_before(
    engine: &Engine,
    session_id: Uuid,
    before_ms: i64,
    before_id: Option<String>,
    limit: i64,
) -> RamariaResult<SessionMessagesView> {
    if before_ms <= 0 {
        return Err(RamariaError::validation("分页游标时间必须为正"));
    }

    let storage = engine.storage_ref();
    if storage.get_session(session_id).await?.is_none() {
        return Err(RamariaError::validation(format!(
            "会话不存在: {session_id}"
        )));
    }

    let limit = limit.clamp(1, MAX_MESSAGE_PAGE);
    let before_id = before_id.filter(|id| !id.is_empty());
    let mut messages = storage
        .list_messages_before(session_id, before_ms, before_id.as_deref(), limit)
        .await?;

    // 本页取满时再探测一条更早消息，避免用总数推断造成的 off-by-one。
    let has_more = match messages.last() {
        Some(oldest) if messages.len() as i64 == limit => {
            let oldest_id = oldest.id.to_string();
            let probe = storage
                .list_messages_before(session_id, oldest.created_at, Some(&oldest_id), 1)
                .await?;
            !probe.is_empty()
        }
        _ => false,
    };

    messages.reverse();
    let total = storage.count_messages(session_id).await?;
    let views = message_views(storage.as_ref(), &messages).await;

    tracing::debug!(
        %session_id,
        returned = views.len(),
        total,
        has_more,
        "会话消息游标分页完成"
    );
    Ok(SessionMessagesView {
        session_id,
        total,
        has_more,
        messages: views,
    })
}

/// 会话详情读取（会话元数据 + 消息页）。
///
/// 流程:
/// 1. 读取会话记录（不存在 → `Validation` 错误）；
/// 2. 读取消息页（与 [`session_messages`] 同一实现：全量正序或分页后翻正）；
/// 3. 组装元数据与消息页。
///
/// 参数:
/// - `engine`: 服务层引擎。
/// - `session_id`: 目标会话。
/// - `limit` / `offset`: 消息分页（`limit` 为 None 全量加载）。
///
/// 返回:
/// - 会话详情视图；会话不存在时返回 `Validation` 错误。
pub(crate) async fn session_detail(
    engine: &Engine,
    session_id: Uuid,
    limit: Option<i64>,
    offset: Option<i64>,
) -> RamariaResult<SessionDetailView> {
    let storage = engine.storage_ref();
    let session = storage
        .get_session(session_id)
        .await?
        .ok_or_else(|| RamariaError::validation(format!("会话不存在: {session_id}")))?;

    let (messages, total, has_more) = message_page(storage, session_id, limit, offset).await?;

    tracing::debug!(
        %session_id,
        returned = messages.len(),
        total,
        has_more,
        "会话详情读取完成"
    );
    Ok(SessionDetailView {
        id: session.id,
        started_at: to_datetime(session.started_at),
        ended_at: session.ended_at.and_then(DateTime::from_timestamp_millis),
        persona_uid: session.persona_uid,
        channel: session.channel,
        total_messages: total,
        has_more,
        messages,
    })
}

/// 会话消息计数（诊断用；查询失败按 0 处理）。
///
/// 说明:
/// - 供入口记录"该会话有多少条消息"的诊断日志，不承载业务判定；
/// - 查询失败不报错（计数缺失不影响主流程），仅记 warn。
pub(crate) async fn count_session_messages(engine: &Engine, session_id: Uuid) -> usize {
    match engine.storage_ref().count_messages(session_id).await {
        Ok(count) => count as usize,
        Err(e) => {
            tracing::warn!(%session_id, error = %e, "会话消息计数失败，按 0 处理");
            0
        }
    }
}

/// 读取会话消息页（全量正序或最新在前分页后翻正，正文按附件描述渲染）。
///
/// 返回:
/// - `(消息视图, total, has_more)`；`total` 为会话消息总数，`has_more` 仅分页路径有效。
async fn message_page(
    storage: &Arc<dyn StorageBackend>,
    session_id: Uuid,
    limit: Option<i64>,
    offset: Option<i64>,
) -> RamariaResult<(Vec<SessionMessageView>, u32, bool)> {
    match limit {
        None => {
            let messages = storage.list_messages(session_id).await?;
            let total = messages.len() as u32;
            let views = message_views(storage.as_ref(), &messages).await;
            Ok((views, total, false))
        }
        Some(limit) => {
            let limit = limit.clamp(1, MAX_MESSAGE_PAGE);
            let offset = offset.unwrap_or(0).max(0);
            let mut messages = storage
                .list_messages_paginated(session_id, limit, offset)
                .await?;
            messages.reverse();
            let total = storage.count_messages(session_id).await?;
            let has_more = (offset + limit) < i64::from(total);
            let views = message_views(storage.as_ref(), &messages).await;
            Ok((views, total, has_more))
        }
    }
}

/// 组装消息视图（`[图片#{hash}]` 占位符按附件描述渲染为 `[图片: {描述}]`）。
async fn message_views(
    storage: &dyn StorageBackend,
    messages: &[Message],
) -> Vec<SessionMessageView> {
    let render_map = load_attachment_render_map(storage, messages).await;
    messages
        .iter()
        .map(|message| {
            let mut view = message_view(message);
            view.content = replace_image_placeholders(&view.content, &render_map);
            view
        })
        .collect()
}

/// 加载消息附件渲染映射（查询失败记 warn 并按空映射降级：正文保留占位符原文）。
async fn load_attachment_render_map(
    storage: &dyn StorageBackend,
    messages: &[Message],
) -> HashMap<String, String> {
    let message_ids: Vec<Uuid> = messages.iter().map(|m| m.id).collect();
    if message_ids.is_empty() {
        return HashMap::new();
    }
    let rows: Vec<MessageAttachment> =
        match storage.list_attachments_by_messages(&message_ids).await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "会话消息附件查询失败，正文保留占位符原文");
                return HashMap::new();
            }
        };
    build_render_map(&rows)
}
