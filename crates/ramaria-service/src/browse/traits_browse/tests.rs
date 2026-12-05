//! crates/ramaria-service/src/browse/traits_browse/tests.rs - 画像反查与历史用例测试
//!
//! 设计特点:
//! - 反查只返回生效特质，按 `score * decay` 降序
//! - 历史按特质过滤、total 为截断前条数、has_more 与条数上限联动
//! - 无证据 / 无历史返回空集合（非错误）；非法入参返回校验错误
//!
//! 安全约束:
//! - 真实 SQLite 临时库；合成数据；不访问网络、不写真实用户数据。

use super::*;
use crate::test_support::{engine_with_db, seed_persona};
use ramaria_core::traits::StoreCrud;
use ramaria_core::types::{
    EvidenceDirection, MemoryEvent, PersonalityTrait, PersonalityTraitHistory, TraitEvidence,
    TraitHistoryAction, TraitLayer, TraitSource, TraitStatus,
};

/// 造一条事件，返回事件 id。
async fn seed_event(storage: &ramaria_storage::SqliteStorage, persona: &str) -> i64 {
    let event = MemoryEvent::new(
        persona.to_string(),
        "一次争执".to_string(),
        "与朋友发生争执".to_string(),
        1_000,
        2_000,
    );
    storage.save_event(&event).await.expect("写入事件应成功")
}

/// 造一条特质（状态可控），返回特质 id。
async fn seed_trait(
    storage: &ramaria_storage::SqliteStorage,
    persona: &str,
    label: &str,
    status: TraitStatus,
    confidence: f64,
) -> i64 {
    let mut t = PersonalityTrait::new(
        persona.to_string(),
        TraitLayer::Primary,
        label.to_string(),
        format!("{label}的含义"),
        TraitSource::Inferred,
        0,
    );
    t.status = status;
    t.confidence = confidence;
    storage.save_trait(&t).await.expect("写入特质应成功")
}

/// 造一条证据。
async fn seed_evidence(
    storage: &ramaria_storage::SqliteStorage,
    trait_id: i64,
    event_id: i64,
    score: f64,
    decay: f64,
) {
    let mut evidence = TraitEvidence::new(trait_id, event_id, EvidenceDirection::Support, score);
    evidence.decay = decay;
    storage
        .save_evidence(&evidence)
        .await
        .expect("写入证据应成功");
}

/// 反查只返回生效特质，按 weight = score * decay 降序。
#[tokio::test]
async fn trait_reverse_returns_active_sorted_by_weight() {
    let (engine, storage, dir) = engine_with_db("trait-reverse").await;
    seed_persona(&storage, "char-0001").await;
    let event_id = seed_event(&storage, "char-0001").await;
    let active_low = seed_trait(&storage, "char-0001", "敏感", TraitStatus::Active, 0.6).await;
    let active_high = seed_trait(&storage, "char-0001", "体贴", TraitStatus::Active, 0.8).await;
    let deprecated = seed_trait(&storage, "char-0001", "冷淡", TraitStatus::Deprecated, 0.9).await;

    seed_evidence(&storage, active_low, event_id, 0.4, 0.5).await;
    seed_evidence(&storage, active_high, event_id, 0.8, 0.5).await;
    seed_evidence(&storage, deprecated, event_id, 0.9, 1.0).await;

    let views = engine
        .trait_reverse(event_id)
        .await
        .expect("事件反查应成功");
    assert_eq!(views.len(), 2, "废弃特质不返回");
    assert_eq!(views[0].trait_label, "体贴");
    assert_eq!(views[1].trait_label, "敏感");
    assert!((views[0].weight - 0.4).abs() < 1e-9, "weight = 0.8 * 0.5");
    assert!((views[1].weight - 0.2).abs() < 1e-9, "weight = 0.4 * 0.5");
    assert_eq!(views[0].layer, "primary");
    assert_eq!(views[0].status, "active");
    assert_eq!(views[0].direction, "support");

    // 无证据事件返回空列表
    let empty = engine
        .trait_reverse(event_id + 999)
        .await
        .expect("无证据事件反查应成功");
    assert!(empty.is_empty());

    let err = engine
        .trait_reverse(0)
        .await
        .expect_err("非正事件 id 应被拒绝");
    assert_eq!(err.category(), "validation");

    let _ = std::fs::remove_dir_all(&dir);
}

/// 造一条历史记录。
fn history(
    persona: &str,
    trait_id: i64,
    action: TraitHistoryAction,
    label: &str,
    created_at: i64,
) -> PersonalityTraitHistory {
    PersonalityTraitHistory {
        id: 0,
        persona_uid: persona.to_string(),
        trait_id,
        action,
        layer: TraitLayer::Primary,
        category: Some("情绪".to_string()),
        trait_label: label.to_string(),
        status: TraitStatus::Active,
        confidence: 0.5,
        evidence_delta: 1.0,
        created_at,
    }
}

/// 历史按特质过滤、时间倒序，total 为截断前条数。
#[tokio::test]
async fn trait_history_filters_and_reports_total() {
    let (engine, storage, dir) = engine_with_db("trait-history").await;
    seed_persona(&storage, "char-0001").await;
    let trait_a = seed_trait(&storage, "char-0001", "敏感", TraitStatus::Active, 0.6).await;
    let trait_b = seed_trait(&storage, "char-0001", "体贴", TraitStatus::Active, 0.7).await;

    for (trait_id, action, label, at) in [
        (trait_a, TraitHistoryAction::Add, "敏感", 1_000_i64),
        (trait_a, TraitHistoryAction::Update, "敏感", 2_000),
        (trait_b, TraitHistoryAction::Add, "体贴", 3_000),
    ] {
        let entry = history("char-0001", trait_id, action, label, at);
        storage
            .append_trait_history(&entry)
            .await
            .expect("写入历史应成功");
    }

    let page = engine
        .trait_history(TraitHistoryRequest {
            persona: "char-0001".to_string(),
            trait_id: Some(trait_a),
            limit: Some(1),
        })
        .await
        .expect("按特质过滤的历史应成功");
    assert_eq!(page.total, 2, "total 为过滤后、截断前条数");
    assert_eq!(page.items.len(), 1);
    assert!(page.has_more);
    assert_eq!(page.items[0].action, "update", "时间倒序，最新在前");
    assert_eq!(page.items[0].trait_label, "敏感");
    assert_eq!(page.items[0].category.as_deref(), Some("情绪"));

    let all = engine
        .trait_history(TraitHistoryRequest {
            persona: "char-0001".to_string(),
            trait_id: None,
            limit: None,
        })
        .await
        .expect("全量历史应成功");
    assert_eq!(all.total, 3);
    assert_eq!(all.items.len(), 3);
    assert!(!all.has_more);
    assert_eq!(all.items[0].created_at, 3_000);

    let unknown = engine
        .trait_history(TraitHistoryRequest {
            persona: "char-9999".to_string(),
            trait_id: None,
            limit: None,
        })
        .await
        .expect("无历史人格应返回空集合");
    assert_eq!(unknown.total, 0);
    assert!(unknown.items.is_empty());

    let err = engine
        .trait_history(TraitHistoryRequest {
            persona: "  ".to_string(),
            trait_id: None,
            limit: None,
        })
        .await
        .expect_err("空白人格应被拒绝");
    assert_eq!(err.category(), "validation");

    let _ = std::fs::remove_dir_all(&dir);
}

/// 历史条数缺省 200、钳制 1..=500。
#[test]
fn history_limit_normalization_clamps_to_bounds() {
    assert_eq!(normalize_history_limit(None), 200);
    assert_eq!(normalize_history_limit(Some(0)), 1);
    assert_eq!(normalize_history_limit(Some(50)), 50);
    assert_eq!(normalize_history_limit(Some(999)), 500);
}
