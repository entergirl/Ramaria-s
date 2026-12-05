//! crates/ramaria-service/src/browse/tests/session_cursor.rs - 会话游标分页用例
//!
//! 设计特点:
//! - 覆盖「加载更早」的页序（时间正序返回）、has_more 与 total
//! - 覆盖同毫秒内 id 次序键的游标递进（不重不漏）
//! - 覆盖非法游标时间与会话不存在的前置校验
//!
//! 安全约束:
//! - 真实 SQLite 临时库；合成数据；不访问网络、不写真实用户数据。

use crate::test_support::{engine_with_db, seed_persona, seed_session_with_messages};
use uuid::Uuid;

/// 游标分页：按最早一条递进加载更早消息，不重不漏且页内时间正序。
#[tokio::test]
async fn session_messages_before_pages_without_gaps_or_duplicates() {
    let (engine, storage, dir) = engine_with_db("session-cursor").await;
    seed_persona(&storage, "char-0001").await;
    let session_id = seed_session_with_messages(&storage, "char-0001", 5, 1_000).await;

    // 第一页：从时间上界之后取最新 2 条
    let first = engine
        .session_messages_before(session_id, 10_000, None, 2)
        .await
        .expect("第一页应成功");
    assert_eq!(first.total, 5, "total 为会话消息总数");
    assert!(first.has_more);
    let first_times: Vec<i64> = first.messages.iter().map(|m| m.created_at).collect();
    assert_eq!(first_times, vec![1_003, 1_004], "页内时间正序");

    // 第二页：以第一页最早一条为游标
    let oldest = first.messages.first().expect("第一页非空");
    let second = engine
        .session_messages_before(
            session_id,
            oldest.created_at,
            Some(oldest.id.to_string()),
            2,
        )
        .await
        .expect("第二页应成功");
    assert!(second.has_more);
    let second_times: Vec<i64> = second.messages.iter().map(|m| m.created_at).collect();
    assert_eq!(second_times, vec![1_001, 1_002]);

    // 第三页：剩余 1 条，无更多
    let oldest = second.messages.first().expect("第二页非空");
    let third = engine
        .session_messages_before(
            session_id,
            oldest.created_at,
            Some(oldest.id.to_string()),
            2,
        )
        .await
        .expect("第三页应成功");
    assert!(!third.has_more);
    let third_times: Vec<i64> = third.messages.iter().map(|m| m.created_at).collect();
    assert_eq!(third_times, vec![1_000]);

    // 三页并集等于全部 5 条，无重复
    let mut ids: Vec<Uuid> = first
        .messages
        .iter()
        .chain(second.messages.iter())
        .chain(third.messages.iter())
        .map(|m| m.id)
        .collect();
    assert_eq!(ids.len(), 5);
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 5);

    let _ = std::fs::remove_dir_all(&dir);
}

/// 非法游标时间与会话不存在均返回业务校验错误。
#[tokio::test]
async fn session_messages_before_validates_inputs() {
    let (engine, storage, dir) = engine_with_db("session-cursor-validation").await;
    seed_persona(&storage, "char-0001").await;
    let session_id = seed_session_with_messages(&storage, "char-0001", 1, 1_000).await;

    let err = engine
        .session_messages_before(session_id, 0, None, 10)
        .await
        .expect_err("非正游标时间应被拒绝");
    assert_eq!(err.category(), "validation");

    let err = engine
        .session_messages_before(Uuid::new_v4(), 10_000, None, 10)
        .await
        .expect_err("未知会话应被拒绝");
    assert_eq!(err.category(), "validation");

    let _ = std::fs::remove_dir_all(&dir);
}
