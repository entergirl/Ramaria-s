//! crates/ramaria-storage/src/repo/traits/tests.rs - 事件证据反查单元测试
//!
//! 设计特点:
//! - 证据与特质 JOIN 的字段往返（方向 / 分层 / 状态 / 分数）
//! - 事件无证据返回空列表
//!
//! 安全约束:
//! - 全部数据为合成样例，不访问网络与真实用户数据。

use super::*;
use crate::database::init_test_pool;
use crate::repo;
use ramaria_core::types::{
    EvidenceDirection, MemoryEvent, PersonalityTrait, TraitLayer, TraitSource, TraitStatus,
};
use sqlx::SqlitePool;

/// 建 persona 与一条事件，返回事件 id。
async fn setup_event(pool: &SqlitePool, persona: &str) -> i64 {
    sqlx::query(
        "INSERT INTO personas (uid, name, kind, seq, source, created_at, updated_at) \
         VALUES (?, ?, 'char', 1, 'local', 0, 0)",
    )
    .bind(persona)
    .bind(persona)
    .execute(pool)
    .await
    .expect("插入 persona fixture 应成功");

    let event = MemoryEvent::new(
        persona.to_string(),
        "一次争执".to_string(),
        "与朋友发生争执".to_string(),
        1_000,
        2_000,
    );
    repo::events::save_event(pool, &event)
        .await
        .expect("写入事件应成功")
}

/// 造一条特质（可指定状态），返回 id。
async fn seed_trait(
    pool: &SqlitePool,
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
    repo::traits::save_trait(pool, &t)
        .await
        .expect("写入特质应成功")
}

/// JOIN 往返：方向 / 分层 / 状态 / 分数按证据行与特质行解析。
#[tokio::test]
async fn list_evidence_by_event_joins_trait_fields() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    let event_id = setup_event(&pool, "char-0001").await;
    let trait_id = seed_trait(&pool, "char-0001", "敏感", TraitStatus::Active, 0.72).await;

    let mut evidence = TraitEvidence::new(trait_id, event_id, EvidenceDirection::Support, 0.8);
    evidence.decay = 0.5;
    repo::traits::save_evidence(&pool, &evidence)
        .await
        .expect("写入证据应成功");

    let rows = list_evidence_by_event(&pool, event_id)
        .await
        .expect("反查应成功");
    assert_eq!(rows.len(), 1);
    let (evidence, trait_row) = &rows[0];
    assert_eq!(evidence.trait_id, trait_id);
    assert_eq!(evidence.event_id, event_id);
    assert_eq!(evidence.direction, EvidenceDirection::Support);
    assert!((evidence.score - 0.8).abs() < 1e-9);
    assert_eq!(trait_row.id, trait_id);
    assert_eq!(trait_row.trait_label, "敏感");
    assert_eq!(trait_row.layer, TraitLayer::Primary);
    assert_eq!(trait_row.status, TraitStatus::Active);
    assert!((trait_row.confidence - 0.72).abs() < 1e-9);
    assert_eq!(
        evidence.occurred_at,
        Some(1_000),
        "occurred_at 取事件开始时间"
    );
}

/// 同一事件的多条证据按证据分数降序（同分按证据 id 降序）。
#[tokio::test]
async fn list_evidence_by_event_orders_by_score() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    let event_id = setup_event(&pool, "char-0001").await;
    let low = seed_trait(&pool, "char-0001", "低分", TraitStatus::Active, 0.3).await;
    let high = seed_trait(&pool, "char-0001", "高分", TraitStatus::Active, 0.9).await;

    for (trait_id, score) in [(low, 0.2), (high, 0.9)] {
        let evidence = TraitEvidence::new(trait_id, event_id, EvidenceDirection::Support, score);
        repo::traits::save_evidence(&pool, &evidence)
            .await
            .expect("写入证据应成功");
    }

    let rows = list_evidence_by_event(&pool, event_id)
        .await
        .expect("反查应成功");
    let labels: Vec<&str> = rows.iter().map(|(_, t)| t.trait_label.as_str()).collect();
    assert_eq!(labels, vec!["高分", "低分"]);
}

/// 无证据的事件返回空列表（非错误）。
#[tokio::test]
async fn list_evidence_by_event_returns_empty_without_evidence() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    let event_id = setup_event(&pool, "char-0001").await;

    let rows = list_evidence_by_event(&pool, event_id)
        .await
        .expect("反查应成功");
    assert!(rows.is_empty());

    let unknown = list_evidence_by_event(&pool, event_id + 999)
        .await
        .expect("未知事件反查应成功");
    assert!(unknown.is_empty());
}
