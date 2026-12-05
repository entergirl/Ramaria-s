//! crates/ramaria-storage/src/repo/messages/tests/cursor.rs - 会话游标分页测试
//!
//! 设计特点:
//! - 同毫秒多条消息的游标递进：按 id 文本序切页，两页不重不漏
//! - 仅给时间游标时严格小于该时间（同毫秒记录不返回）
//!
//! 安全约束:
//! - 全部数据为合成样例，不访问网络与真实用户数据。

use super::*;

// =========================================================
// 会话游标分页（加载更早）
// =========================================================

/// 同毫秒多条消息的游标分页不重不漏（id 文本序为同刻次序键）。
#[tokio::test]
async fn list_before_cursor_handles_same_millisecond_messages() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    let session_id = setup_fixture(&pool).await;

    // 6 条同一毫秒 + 1 条更早；id 随机，顺序由 id 文本降序决定。
    let mut same_ts_ids = Vec::new();
    for i in 0..6 {
        let mut msg = make_message(session_id, Some(&format!("fp-cursor-same-{i}")));
        msg.created_at = 5_000;
        same_ts_ids.push(msg.id);
        save_import(&pool, &msg).await.expect("写入同毫秒消息成功");
    }
    let mut earlier = make_message(session_id, Some("fp-cursor-earlier"));
    earlier.created_at = 4_000;
    let earlier_id = earlier.id;
    save_import(&pool, &earlier)
        .await
        .expect("写入更早消息成功");

    // 第一页：从时间上界之后开始，取 4 条（同毫秒按 id 降序）。
    let page1 = list_before(&pool, session_id, 6_000, None, 4)
        .await
        .expect("第一页应成功");
    assert_eq!(page1.len(), 4);
    assert!(
        page1.iter().all(|m| m.created_at == 5_000),
        "第一页应全部来自同一毫秒"
    );
    let page1_ids: Vec<Uuid> = page1.iter().map(|m| m.id).collect();
    let mut expected_same: Vec<Uuid> = same_ts_ids.clone();
    expected_same.sort_by_key(|id| std::cmp::Reverse(id.to_string()));
    assert_eq!(
        page1_ids,
        expected_same[..4].to_vec(),
        "同毫秒内按 id 文本降序"
    );

    // 第二页：以第一页最早一条为游标，剩余同毫秒 2 条 + 更早 1 条。
    let cursor = page1.last().expect("第一页非空");
    let page2 = list_before(
        &pool,
        session_id,
        cursor.created_at,
        Some(&cursor.id.to_string()),
        4,
    )
    .await
    .expect("第二页应成功");
    assert_eq!(page2.len(), 3);
    assert_eq!(page2.last().expect("第二页非空").id, earlier_id);
    let page2_same = &page2[..2];
    assert!(page2_same.iter().all(|m| m.created_at == 5_000));
    for msg in page2_same {
        assert!(
            msg.id.to_string() < cursor.id.to_string(),
            "第二页同毫秒消息应严格早于游标"
        );
    }

    // 不重不漏：两页并集等于全部 7 条。
    let mut seen: Vec<Uuid> = page1.iter().chain(page2.iter()).map(|m| m.id).collect();
    let total = count_by_session(&pool, session_id).await.unwrap();
    assert_eq!(seen.len(), total as usize);
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), total as usize, "两页之间不得重复");

    // 第三页：以第二页最早一条为游标，已无更早消息。
    let last = page2.last().expect("第二页非空");
    let page3 = list_before(
        &pool,
        session_id,
        last.created_at,
        Some(&last.id.to_string()),
        4,
    )
    .await
    .expect("第三页应成功");
    assert!(page3.is_empty(), "更早消息耗尽后应为空页");

    // 仅给时间（不传 id）：严格小于该时间，同毫秒记录不返回。
    let strict = list_before(&pool, session_id, 5_000, None, 10)
        .await
        .expect("仅时间游标应成功");
    assert_eq!(strict.len(), 1);
    assert_eq!(strict[0].id, earlier_id);
}
