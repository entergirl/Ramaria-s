//! crates/ramaria-storage/src/repo/messages/cursor.rs - 按游标加载更早消息
//!
//! 设计特点:
//! - 游标由 `(created_at, id)` 组成：同毫秒内以 id 文本序为次序键，跨页不重不漏
//! - 仅给时间时按 `created_at < ?` 过滤，同毫秒记录不返回
//! - 排序固定 `created_at DESC, id DESC`，与游标比较方向一致
//! - `limit` 经 1..=1000 钳制，防御超大请求
//! - 复用本模块 `MessageRow` 解析，列集合与 `list_by_session` 保持一致

use super::MessageRow;
use crate::repo::StorageResultExt;
use ramaria_core::error::RamariaResult;
use ramaria_core::types::Message;
use sqlx::SqlitePool;
use uuid::Uuid;

/// 按游标向前加载更早的消息。
///
/// 参数:
/// - `pool`: 数据库连接池。
/// - `session_id`: 会话 ID。
/// - `before_ms`: 游标时间（Unix 毫秒）。
/// - `before_id`: 游标消息 id（同毫秒内的次序键，`None` 时只按时间过滤）。
/// - `limit`: 本页最大条数。
///
/// 返回:
/// - 严格早于游标的消息（`created_at DESC, id DESC`）；无更早消息时为空。
pub async fn list_before(
    pool: &SqlitePool,
    session_id: Uuid,
    before_ms: i64,
    before_id: Option<&str>,
    limit: i64,
) -> RamariaResult<Vec<Message>> {
    let limit = limit.clamp(1, 1000);
    let rows = match before_id {
        Some(before_id) => {
            sqlx::query_as::<_, MessageRow>(
                "SELECT id, session_id, role, content, created_at, source, import_fingerprint, persona_uid, is_proactive, sender_ref, sender_name, platform_message_id, recalled_at
                 FROM messages
                 WHERE session_id = ? AND (created_at < ? OR (created_at = ? AND id < ?))
                 ORDER BY created_at DESC, id DESC LIMIT ?",
            )
            .bind(session_id.to_string())
            .bind(before_ms)
            .bind(before_ms)
            .bind(before_id)
            .bind(limit)
            .fetch_all(pool)
            .await
            .storage_err("游标查询消息列表失败")?
        }
        None => sqlx::query_as::<_, MessageRow>(
            "SELECT id, session_id, role, content, created_at, source, import_fingerprint, persona_uid, is_proactive, sender_ref, sender_name, platform_message_id, recalled_at
             FROM messages
             WHERE session_id = ? AND created_at < ?
             ORDER BY created_at DESC, id DESC LIMIT ?",
        )
        .bind(session_id.to_string())
        .bind(before_ms)
        .bind(limit)
        .fetch_all(pool)
        .await
        .storage_err("游标查询消息列表失败")?,
    };
    rows.into_iter()
        .map(|r| r.into_message())
        .collect::<RamariaResult<Vec<_>>>()
}
