//! crates/ramaria-memory/src/l1/summarizer/tests/repair.rs - 解析失败修复重试
//!
//! 设计特点:
//! - 由 父测试模块 以 mod repair; 收纳，经 use super::* 取用共享夹具与被测项。
//! - 覆盖首轮失败后重试成功、连续失败降级与重试请求不回显上次响应。
//! - 用例为确定性断言，可离线运行。

use super::*;

// =========================================================
// 修复重试
// =========================================================

/// 首轮解析失败（截断 JSON）→ 修复重试成功：调用数 2，字段按成功路径落库。
#[tokio::test]
async fn parse_failure_retries_once_and_succeeds() {
    use crate::l1::mock::MockLlmProvider;

    let sid = Uuid::new_v4();
    let storage = MockStorage::new();
    storage.add_messages(
        sid,
        vec![
            user_msg(sid, 0, "今天想聊聊项目进度"),
            target_msg(sid, 1000, "好，我听着"),
        ],
    );

    let llm = MockLlmProvider::new("test-model");
    // 首轮：截断 JSON（含哨兵文本，用于验证重试请求不回显）；重试：合法 JSON
    llm.set_responses(vec![
        r#"{"summary":"TRUNCATED-RAW 未完成"#.to_string(),
        llm_json("重试成功摘要", None),
    ]);

    let config = L1SummarizerConfig {
        persona_uid: Some("char-0001".into()),
        temperature: 0.3,
        max_tokens: 512,
        ..Default::default()
    };

    let summarizer = L1Summarizer::new(&llm, &storage, config);
    let result = summarizer
        .summarize_session(sid)
        .await
        .expect("修复重试应成功");

    assert_eq!(result.summary, "重试成功摘要");
    assert_eq!(result.keywords.as_deref(), Some("测试,关键词"));
    assert_eq!(storage.saved_l1_entries().len(), 1, "只落一条 L1");
    assert_eq!(llm.call_count(), 2, "解析失败只重试一次");

    let requests = llm.requests();
    assert_eq!(requests.len(), 2);
    assert_ne!(
        requests[0].request_id, requests[1].request_id,
        "重试应使用新的 request_id"
    );
    assert_eq!(
        requests[1].temperature, requests[0].temperature,
        "重试沿用 temperature"
    );
    assert_eq!(
        requests[1].max_tokens, requests[0].max_tokens,
        "重试沿用 max_tokens"
    );
    assert!(
        requests[1].user_message.contains("修复要求"),
        "重试请求应追加修复要求"
    );
    assert!(
        requests[1].user_message.contains("今天想聊聊项目进度"),
        "重试请求保留原任务与对话内容"
    );
    assert!(
        !requests[1].user_message.contains("TRUNCATED-RAW"),
        "修复提示词不得回显上一次原始响应"
    );
}

/// 单块连续两次解析失败 → 返回校验错误，且无任何写入。
#[tokio::test]
async fn double_parse_failure_returns_error_without_write() {
    use crate::l1::mock::MockLlmProvider;

    let sid = Uuid::new_v4();
    let storage = MockStorage::new();
    storage.add_messages(
        sid,
        vec![
            user_msg(sid, 0, "单块消息"),
            target_msg(sid, 1000, "单块回复"),
        ],
    );

    let llm = MockLlmProvider::new("test-model");
    llm.set_responses(vec!["坏1".to_string(), "坏2".to_string()]);

    let summarizer = L1Summarizer::new(&llm, &storage, L1SummarizerConfig::default());
    let err = summarizer
        .summarize_session(sid)
        .await
        .expect_err("两次解析失败应返回错误");

    assert!(
        err.to_string().contains("修复重试后仍解析失败"),
        "错误应带重试后仍失败的上下文: {err}"
    );
    assert_eq!(llm.call_count(), 2, "最多一次重试");
    assert!(storage.saved_l1_entries().is_empty(), "失败不应有任何写入");
}

/// 块级降级不变：块1 两轮均失败 → 该块无行，块2 照常生成。
#[tokio::test]
async fn double_parse_failure_degrades_block_and_later_block_continues() {
    use crate::l1::mock::MockLlmProvider;
    use crate::utt::UttSplitterConfig;

    let sid = Uuid::new_v4();
    let storage = MockStorage::new();
    let t2 = 31 * 60_000;
    storage.add_messages(
        sid,
        vec![
            user_msg(sid, 0, "块1：用户开场"),
            target_msg(sid, 1000, "块1：助手回应"),
            user_msg(sid, t2, "块2：用户继续提问"),
            target_msg(sid, t2 + 1000, "块2：助手回复"),
        ],
    );

    let llm = MockLlmProvider::new("test-model");
    llm.set_responses(vec![
        "坏响应1".to_string(),
        "坏响应2".to_string(),
        llm_json("块2 摘要", Some("转折")),
    ]);

    let config = L1SummarizerConfig {
        persona_uid: Some("char-0001".into()),
        utt_splitter: Some(UttSplitterConfig {
            theta_gap_minutes: 30,
            max_msgs_per_block: 40,
        }),
        ..Default::default()
    };

    let summarizer = L1Summarizer::new(&llm, &storage, config);
    let result = summarizer.summarize_session(sid).await;
    assert!(result.is_ok(), "块失败应降级继续: {:?}", result.err());

    let saved = storage.saved_l1_entries();
    assert_eq!(saved.len(), 1, "失败块不写库，成功块照常写库");
    assert_eq!(saved[0].summary, "块2 摘要");
    assert_eq!(llm.call_count(), 3, "失败块首轮 + 一次重试，成功块一次");
}
