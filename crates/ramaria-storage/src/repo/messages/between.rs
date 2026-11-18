//! crates/ramaria-storage/src/repo/messages/between.rs - 按消息区间取原文
//!
//! 设计特点:
//! - 以 SQLite 隐式 `rowid` 划区间：起止消息即区间端点的行序位置，避免额外时间排序开销
//! - 子查询同时约束 `session_id`：起止消息属于其它会话时返回空，不会跨会话串读
//! - 起止任一不存在 → 子查询为 NULL → `BETWEEN` 恒假 → 空列表（不报错）
//! - 起止反序 → 区间上界小于下界 → 空列表（调用方不需要交换端点）
//! - 复用本模块 `MessageRow` 解析，列集合与 `list_by_session` 保持一致

use super::MessageRow;
use crate::repo::StorageResultExt;
use ramaria_core::error::RamariaResult;
use ramaria_core::types::Message;
use sqlx::SqlitePool;
use uuid::Uuid;

/// 按消息区间加载原文（含起止两端，按行序升序）。
///
/// 参数:
/// - `pool`: 数据库连接池。
/// - `session_id`: 会话 ID（起止消息须属于该会话）。
/// - `start_msg_id`: 区间首条消息 ID。
/// - `end_msg_id`: 区间末条消息 ID。
///
/// 返回:
/// - 区间内消息；端点缺失、跨会话或起止反序时为空列表。
pub async fn list_between(
    pool: &SqlitePool,
    session_id: Uuid,
    start_msg_id: Uuid,
    end_msg_id: Uuid,
) -> RamariaResult<Vec<Message>> {
    let rows = sqlx::query_as::<_, MessageRow>(
        "SELECT id, session_id, role, content, created_at, source, import_fingerprint, persona_uid, is_proactive, sender_ref, sender_name, platform_message_id, recalled_at
         FROM messages
         WHERE session_id = ?1
           AND rowid BETWEEN (SELECT rowid FROM messages WHERE id = ?2 AND session_id = ?1)
                         AND (SELECT rowid FROM messages WHERE id = ?3 AND session_id = ?1)
         ORDER BY rowid ASC",
    )
    .bind(session_id.to_string())
    .bind(start_msg_id.to_string())
    .bind(end_msg_id.to_string())
    .fetch_all(pool)
    .await
    .storage_err("按区间查询消息失败")?;

    rows.into_iter()
        .map(|row| row.into_message())
        .collect::<RamariaResult<Vec<_>>>()
}

#[cfg(test)]
mod tests;
