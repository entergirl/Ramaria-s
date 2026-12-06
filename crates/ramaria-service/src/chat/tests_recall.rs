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
    engine_with_db, seed_l1, seed_persona, seed_persona_kind, seed_session_with_messages,
};
use crate::types::{DEFAULT_PERSONA_UID, EvalChatOptions};
use ramaria_core::traits::StoreCrud;
use ramaria_core::types::{MemoryEvent, MemoryL1, PersonaKind, now_ms};
use ramaria_memory::chat::MemoryUnitKind;
use ramaria_storage::SqliteStorage;
use uuid::Uuid;

/// 一天毫秒数（查询时钟用例的时间刻度）。
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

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

    // 区间片段默认上限 0（关闭），本用例显式开启以验证片段路径
    let mut config = (*engine.config()).clone();
    config.utt.excerpt_max_chars = 400;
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

    // 区间片段默认上限 0（关闭），本用例显式开启以验证片段路径
    let mut config = (*engine.config()).clone();
    config.utt.excerpt_max_chars = 400;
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

// =========================================================
// 检索查询清洗
// =========================================================

/// 检索查询剥离题面时间前缀：只有前缀词命中的 L1 不被召回，正文命中的 L1 正常召回。
#[tokio::test]
async fn step_recall_strips_question_time_prefix_from_query() {
    let (engine, storage, dir) = engine_with_db("recall-query-clean").await;
    seed_persona(&storage, DEFAULT_PERSONA_UID).await;

    let base = now_ms() - 60_000;
    let prefix_doc = seed_l1(
        &storage,
        DEFAULT_PERSONA_UID,
        "提问时间相关的记录",
        Some("提问时间"),
        base,
    )
    .await;
    let answer_doc = seed_l1(
        &storage,
        DEFAULT_PERSONA_UID,
        "用户参加了半程马拉松",
        Some("马拉松"),
        base + 1,
    )
    .await;

    let config = engine.config();
    let (_, labels, _, _, _) = step_recall(
        &engine,
        storage.as_ref(),
        &config,
        DEFAULT_PERSONA_UID,
        "（提问时间：2025-06-15）半程马拉松",
        None,
    )
    .await
    .expect("召回应成功");

    assert!(
        labels.contains(&format!("L1:{answer_doc}")),
        "正文命中的 L1 应被召回: {labels:?}"
    );
    assert!(
        !labels.contains(&format!("L1:{prefix_doc}")),
        "题面前缀不应参与检索匹配: {labels:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 清洗不绕过时间过滤：as_of 之后的 L1 不进入召回，之前的照常进入。
#[tokio::test]
async fn step_recall_keeps_time_filter_after_query_cleaning() {
    let (engine, storage, dir) = engine_with_db("recall-query-clean-clock").await;
    seed_persona(&storage, DEFAULT_PERSONA_UID).await;

    let ask_time = now_ms();
    let past_doc = seed_l1(
        &storage,
        DEFAULT_PERSONA_UID,
        "用户参加了半程马拉松",
        Some("马拉松"),
        ask_time - DAY_MS,
    )
    .await;
    let future_doc = seed_l1(
        &storage,
        DEFAULT_PERSONA_UID,
        "用户计划参加半程马拉松",
        Some("马拉松"),
        ask_time + DAY_MS,
    )
    .await;

    let config = engine.config();
    let eval = EvalChatOptions {
        as_of_ms: Some(ask_time),
        ..EvalChatOptions::default()
    };
    let (_, labels, _, _, _) = step_recall(
        &engine,
        storage.as_ref(),
        &config,
        DEFAULT_PERSONA_UID,
        "（提问时间：2025-06-15）半程马拉松",
        Some(&eval),
    )
    .await
    .expect("召回应成功");

    assert!(
        labels.contains(&format!("L1:{past_doc}")),
        "as_of 之前的 L1 应被召回: {labels:?}"
    );
    assert!(
        !labels.contains(&format!("L1:{future_doc}")),
        "as_of 之后的 L1 应被过滤: {labels:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// =========================================================
// L2 事件到原文（两级召回，011）
// =========================================================

/// 造一条带源 L1 区间与消息的 L2 事件；返回 (事件 id, 源 L1 id)。
async fn seed_event_with_source(
    storage: &SqliteStorage,
    keyword: &str,
    l1_summary: &str,
) -> (i64, Uuid) {
    let session_id =
        seed_session_with_messages(storage, DEFAULT_PERSONA_UID, 5, now_ms() - 60_000).await;
    let messages = storage
        .list_messages(session_id)
        .await
        .expect("读取消息应成功");

    let mut l1 = MemoryL1::new(session_id, l1_summary.to_string(), None);
    l1.persona_uid = Some(DEFAULT_PERSONA_UID.to_string());
    l1.created_at = now_ms() - 60_000;
    l1.start_msg_id = Some(messages[1].id);
    l1.end_msg_id = Some(messages[3].id);
    storage.save_memory_l1(&l1).await.expect("写入 L1 应成功");

    let mut event = MemoryEvent::new(
        DEFAULT_PERSONA_UID.to_string(),
        format!("{keyword}计划"),
        format!("讨论{keyword}的安排"),
        now_ms() - 60_000,
        now_ms() - 59_000,
    );
    event.keywords = Some(keyword.to_string());
    event.share = 1.0;
    event.confidence = 0.9;
    let event_id = storage.save_event(&event).await.expect("写入事件应成功");
    storage
        .save_event_source(event_id, l1.id, 1.0)
        .await
        .expect("写入事件来源应成功");
    (event_id, l1.id)
}

/// L2 命中后按源 L1 区间产出 `L2Excerpt`：含区间消息、分数沿用该 L2 命中。
#[tokio::test]
async fn step_recall_emits_l2_excerpt_from_event_source() {
    let (engine, storage, dir) = engine_with_db("recall-l2-excerpt").await;
    seed_persona(&storage, DEFAULT_PERSONA_UID).await;
    let (event_id, _) = seed_event_with_source(&storage, "露营", "无关摘要").await;

    // 区间片段默认上限 0（关闭），本用例显式开启以验证片段路径
    let mut config = (*engine.config()).clone();
    config.utt.excerpt_max_chars = 400;
    let (_, _, _, _, units) = step_recall(
        &engine,
        storage.as_ref(),
        &config,
        DEFAULT_PERSONA_UID,
        "露营",
        None,
    )
    .await
    .expect("召回应成功");

    let summary = units
        .iter()
        .find(|unit| unit.kind == MemoryUnitKind::L2Event)
        .expect("应产出 L2 事件摘要单元");
    let excerpt = units
        .iter()
        .find(|unit| unit.kind == MemoryUnitKind::L2Excerpt)
        .expect("L2 命中应产出溯源原文片段");
    assert!(
        excerpt.id.starts_with(&format!("L2:{event_id}#excerpt:")),
        "片段标识应指向事件与源 L1: {}",
        excerpt.id
    );
    assert!(
        excerpt.text.contains("消息内容 1")
            && excerpt.text.contains("消息内容 2")
            && excerpt.text.contains("消息内容 3"),
        "片段含源 L1 区间消息: {}",
        excerpt.text
    );
    assert!(!excerpt.text.contains("消息内容 4"), "区间外消息不进入片段");
    assert_eq!(excerpt.score, summary.score, "片段分数沿用该 L2 命中");

    let _ = std::fs::remove_dir_all(&dir);
}

/// L1 片段与 L2 片段同区间去重：只保留先构造的一段。
#[tokio::test]
async fn step_recall_dedupes_l1_and_l2_excerpt_by_interval() {
    let (engine, storage, dir) = engine_with_db("recall-excerpt-dedupe").await;
    seed_persona(&storage, DEFAULT_PERSONA_UID).await;
    // L1 摘要同样命中查询，使 L1 片段与 L2 溯源片段指向同一消息区间。
    seed_event_with_source(&storage, "露营", "用户聊了露营计划").await;

    // 区间片段默认上限 0（关闭），本用例显式开启以验证片段路径
    let mut config = (*engine.config()).clone();
    config.utt.excerpt_max_chars = 400;
    let (_, _, _, _, units) = step_recall(
        &engine,
        storage.as_ref(),
        &config,
        DEFAULT_PERSONA_UID,
        "露营",
        None,
    )
    .await
    .expect("召回应成功");

    let excerpts: Vec<_> = units.iter().filter(|unit| unit.kind.is_excerpt()).collect();
    assert_eq!(excerpts.len(), 1, "同一区间只保留一段原文: {excerpts:?}");
    assert!(
        excerpts[0].text.contains("消息内容 1"),
        "保留先构造的区间原文: {}",
        excerpts[0].text
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 片段闸门关闭（上限为 0）：不产出 `L2Excerpt`（摘要路不受影响）。
#[tokio::test]
async fn step_recall_skips_l2_excerpt_when_gate_closed() {
    let (engine, storage, dir) = engine_with_db("recall-l2-excerpt-gate").await;
    seed_persona(&storage, DEFAULT_PERSONA_UID).await;
    seed_event_with_source(&storage, "露营", "无关摘要").await;

    let mut config = (*engine.config()).clone();
    config.utt.excerpt_max_chars = 0;
    let (_, _, _, _, units) = step_recall(
        &engine,
        storage.as_ref(),
        &config,
        DEFAULT_PERSONA_UID,
        "露营",
        None,
    )
    .await
    .expect("召回应成功");
    assert!(
        units
            .iter()
            .all(|unit| unit.kind != MemoryUnitKind::L2Excerpt),
        "片段上限为 0 时不产出来源片段"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 人格类型不在原文白名单：同一事件不产出 `L2Excerpt`。
#[tokio::test]
async fn step_recall_skips_l2_excerpt_for_persona_outside_whitelist() {
    let (engine, storage, dir) = engine_with_db("recall-l2-excerpt-whitelist").await;
    seed_persona_kind(&storage, DEFAULT_PERSONA_UID, PersonaKind::Rama).await;
    seed_event_with_source(&storage, "露营", "无关摘要").await;

    // 区间片段默认上限 0（关闭），本用例显式开启以验证片段路径
    let mut config = (*engine.config()).clone();
    config.utt.excerpt_max_chars = 400;
    let (_, _, _, _, units) = step_recall(
        &engine,
        storage.as_ref(),
        &config,
        DEFAULT_PERSONA_UID,
        "露营",
        None,
    )
    .await
    .expect("召回应成功");
    assert!(
        units
            .iter()
            .all(|unit| unit.kind != MemoryUnitKind::L2Excerpt),
        "白名单外人格不产出来源片段"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
