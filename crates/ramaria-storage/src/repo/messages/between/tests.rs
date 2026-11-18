//! crates/ramaria-storage/src/repo/messages/between/tests.rs - 消息区间查询单元测试
//!
//! 设计特点:
//! - 覆盖精确区间、端点缺失、起止反序与跨会话隔离四类边界
//! - 使用真实 SQLite 测试库（全量 migration），直接断言行序与正文
//! - 合成数据，不涉及真实用户内容

use super::*;
use crate::database::init_test_pool;
use ramaria_core::types::{MessageRole, MessageSource};

/// 插入 persona 与 session fixture，满足 messages 的外键约束。
async fn setup_fixture(pool: &SqlitePool) -> Uuid {
    sqlx::query(
        "INSERT OR IGNORE INTO personas (uid, name, kind, seq, source, created_at, updated_at) \
         VALUES ('char-0001', '测试', 'char', 1, 'local', 0, 0)",
    )
    .execute(pool)
    .await
    .expect("插入 persona fixture 应成功");
    let session_id = Uuid::new_v4();
    sqlx::query("INSERT INTO sessions (id, started_at) VALUES (?, 0)")
        .bind(session_id.to_string())
        .execute(pool)
        .await
        .expect("插入 session fixture 应成功");
    session_id
}

/// 按顺序插入 `count` 条消息并返回其 id（行序 = 插入序）。
async fn insert_messages(pool: &SqlitePool, session_id: Uuid, count: usize) -> Vec<Uuid> {
    let mut ids = Vec::with_capacity(count);
    for index in 0..count {
        let message = Message {
            id: Uuid::new_v4(),
            session_id,
            role: MessageRole::User,
            content: format!("消息 {index}"),
            created_at: 1000 + index as i64,
            source: MessageSource::Local,
            fingerprint: None,
            persona_uid: Some("char-0001".to_string()),
            is_proactive: false,
            sender_ref: None,
            sender_name: None,
            platform_message_id: None,
            recalled_at: None,
        };
        crate::repo::messages::save(pool, &message)
            .await
            .expect("写入消息应成功");
        ids.push(message.id);
    }
    ids
}

/// 精确区间：取第 2~4 条，顺序与正文一致。
#[tokio::test]
async fn returns_exact_range_in_order() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    let session_id = setup_fixture(&pool).await;
    let ids = insert_messages(&pool, session_id, 5).await;

    let messages = list_between(&pool, session_id, ids[1], ids[3])
        .await
        .expect("区间查询应成功");

    assert_eq!(messages.len(), 3, "含起止两端");
    let contents: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
    assert_eq!(contents, vec!["消息 1", "消息 2", "消息 3"]);
    assert_eq!(messages.first().map(|m| m.id), Some(ids[1]));
    assert_eq!(messages.last().map(|m| m.id), Some(ids[3]));
}

/// 端点缺失：任一端不存在返回空列表，不报错。
#[tokio::test]
async fn missing_endpoint_yields_empty() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    let session_id = setup_fixture(&pool).await;
    let ids = insert_messages(&pool, session_id, 3).await;
    let absent = Uuid::new_v4();

    assert!(
        list_between(&pool, session_id, absent, ids[1])
            .await
            .expect("缺失起点应降级为空")
            .is_empty()
    );
    assert!(
        list_between(&pool, session_id, ids[0], absent)
            .await
            .expect("缺失终点应降级为空")
            .is_empty()
    );
}

/// 起止反序：返回空列表，不做端点交换。
#[tokio::test]
async fn reversed_range_yields_empty() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    let session_id = setup_fixture(&pool).await;
    let ids = insert_messages(&pool, session_id, 3).await;

    let messages = list_between(&pool, session_id, ids[2], ids[0])
        .await
        .expect("反序查询应成功");
    assert!(messages.is_empty(), "反序不自动交换端点");
}

/// 跨会话隔离：端点属于其它会话时返回空，不串读本会话消息。
#[tokio::test]
async fn endpoints_from_other_session_yield_empty() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    let session_a = setup_fixture(&pool).await;
    let session_b = setup_fixture(&pool).await;
    let ids_a = insert_messages(&pool, session_a, 3).await;
    let ids_b = insert_messages(&pool, session_b, 3).await;

    let messages = list_between(&pool, session_a, ids_b[0], ids_b[2])
        .await
        .expect("跨会话端点应降级为空");
    assert!(messages.is_empty(), "端点不属于该会话时不得串读");
    // 本会话端点仍正常（确认夹具本身有效）
    assert_eq!(
        list_between(&pool, session_a, ids_a[0], ids_a[1])
            .await
            .expect("本会话区间应成功")
            .len(),
        2
    );
}
