//! crates/ramaria-service/src/chat/tests_recall.rs - Ramaria 记忆召回的 L1 单元测试
//!
//! 设计特点:
//! - 由 chat 模块以 `#[cfg(test)] mod tests_recall;` 收纳：覆盖 L1 时段/实体渲染与区间片段候选
//! - 使用真实 SQLite 临时库 + 无嵌入 mock LLM，走索引未就绪的 BM25 降级召回
//! - 只断言单元类别、正文与分数继承关系，不复制选择算法细节
//!
//! 安全约束:
//! - 仅使用合成样例数据与临时目录，不涉及真实 API key / 网络调用 / 用户数据。

use super::step_recall;
use crate::test_support::{
    engine_with_db, seed_persona, seed_persona_kind, seed_session_with_messages,
};
use crate::types::DEFAULT_PERSONA_UID;
use ramaria_core::traits::StoreCrud;
use ramaria_core::types::{MemoryL1, PersonaKind, now_ms};
use ramaria_memory::chat::MemoryUnitKind;
use ramaria_storage::SqliteStorage;
use uuid::Uuid;

/// 造一条覆盖消息区间 [1,3] 的 L1 摘要（含时段 / 氛围 / 实体槽位）。
async fn seed_range_l1(storage: &SqliteStorage) -> Uuid {
    let session_id =
        seed_session_with_messages(storage, DEFAULT_PERSONA_UID, 5, now_ms() - 60_000).await;
    let messages = storage
        .list_messages(session_id)
        .await
        .expect("读取消息应成功");

    let mut l1 = MemoryL1::new(
        session_id,
        "用户最近工作压力很大，常常加班到深夜".to_string(),
        Some("夜间".to_string()),
    );
    l1.persona_uid = Some(DEFAULT_PERSONA_UID.to_string());
    l1.keywords = Some("工作压力,加班".to_string());
    l1.atmosphere = Some("疲惫".to_string());
    l1.context_json = Some(r#"{"entities":{"persons":["小林"]}}"#.to_string());
    l1.start_msg_id = Some(messages[1].id);
    l1.end_msg_id = Some(messages[3].id);
    l1.created_at = now_ms() - 60_000;
    storage.save_memory_l1(&l1).await.expect("写入 L1 应成功");
    l1.id
}

/// 片段闸门开启：L1 摘要带时段与实体，并另附一条区间片段单元（分数沿用命中）。
#[tokio::test]
async fn step_recall_emits_l1_excerpt_when_gate_open() {
    let (engine, storage, dir) = engine_with_db("recall-l1-excerpt").await;
    seed_persona(&storage, DEFAULT_PERSONA_UID).await;
    seed_range_l1(&storage).await;

    let config = engine.config();
    let (_, _, _, _, units) = step_recall(
        &engine,
        storage.as_ref(),
        &config,
        DEFAULT_PERSONA_UID,
        "工作压力",
        None,
    )
    .await
    .expect("召回应成功");

    let summary = units
        .iter()
        .find(|unit| unit.kind == MemoryUnitKind::L1Summary)
        .expect("应产出 L1 摘要单元");
    assert!(
        summary.text.starts_with("(L1) 夜间 — "),
        "L1 行带时段: {}",
        summary.text
    );
    assert!(summary.text.contains("实体：小林"), "L1 行带实体槽位");

    let excerpt = units
        .iter()
        .find(|unit| unit.kind == MemoryUnitKind::L1Excerpt)
        .expect("应产出 L1 区间片段单元");
    assert!(excerpt.id.ends_with("#excerpt"), "片段标识带后缀");
    assert!(
        excerpt.text.contains("消息内容 1")
            && excerpt.text.contains("消息内容 2")
            && excerpt.text.contains("消息内容 3"),
        "片段含区间起止与中间消息: {}",
        excerpt.text
    );
    assert!(
        !excerpt.text.contains("消息内容 4"),
        "区间外消息不进入片段: {}",
        excerpt.text
    );
    assert_eq!(excerpt.score, summary.score, "片段分数沿用该 L1 命中");

    let _ = std::fs::remove_dir_all(&dir);
}

/// 片段上限为 0：不产出片段单元，L1 摘要单元照常返回。
#[tokio::test]
async fn step_recall_skips_excerpt_when_limited_to_zero() {
    let (engine, storage, dir) = engine_with_db("recall-l1-no-excerpt").await;
    seed_persona(&storage, DEFAULT_PERSONA_UID).await;
    seed_range_l1(&storage).await;

    let mut config = (*engine.config()).clone();
    config.utt.excerpt_max_chars = 0;
    let (_, _, _, _, units) = step_recall(
        &engine,
        storage.as_ref(),
        &config,
        DEFAULT_PERSONA_UID,
        "工作压力",
        None,
    )
    .await
    .expect("召回应成功");

    assert!(
        units
            .iter()
            .all(|unit| unit.kind != MemoryUnitKind::L1Excerpt),
        "上限为 0 时不注入区间片段"
    );
    assert!(
        units
            .iter()
            .any(|unit| unit.kind == MemoryUnitKind::L1Summary),
        "L1 摘要单元不受影响"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 人格类型不在原文白名单：不产出片段单元（摘要路仍照常召回）。
#[tokio::test]
async fn step_recall_skips_excerpt_for_persona_outside_whitelist() {
    let (engine, storage, dir) = engine_with_db("recall-l1-excerpt-whitelist").await;
    seed_persona_kind(&storage, DEFAULT_PERSONA_UID, PersonaKind::Rama).await;
    seed_range_l1(&storage).await;

    let config = engine.config();
    let (_, _, _, _, units) = step_recall(
        &engine,
        storage.as_ref(),
        &config,
        DEFAULT_PERSONA_UID,
        "工作压力",
        None,
    )
    .await
    .expect("召回应成功");

    assert!(
        units
            .iter()
            .all(|unit| unit.kind != MemoryUnitKind::L1Excerpt),
        "白名单外人格不注入区间片段"
    );
    assert!(
        units
            .iter()
            .any(|unit| unit.kind == MemoryUnitKind::L1Summary),
        "摘要路不受原文白名单约束"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
