//! crates/ramaria-storage/src/tests/personality_trait.rs - 人格特质与证据存储测试
//!
//! 设计特点:
//! - 覆盖人格特质写入与按 persona 读取
//! - 覆盖特质置信度与状态更新
//! - 覆盖特质来源改写（Manual → Inferred 接管）
//! - 覆盖证据写入与按特质读取

use super::*;

#[tokio::test]
async fn personality_trait_crud() {
    let storage = setup().await;
    let p = Persona::new(
        "user-0001".into(),
        "用户".into(),
        PersonaKind::User,
        1,
        "local".into(),
    );
    storage.create_persona(&p).await.unwrap();

    let pt = PersonalityTrait::new(
        "user-0001".into(),
        TraitLayer::Base,
        "温和".into(),
        "待人温和".into(),
        TraitSource::Inferred,
        0,
    );
    let pt_id = storage.save_trait(&pt).await.unwrap();
    assert!(pt_id > 0);

    let traits = storage.list_traits_by_persona("user-0001").await.unwrap();
    assert_eq!(traits.len(), 1);
    assert_eq!(traits[0].trait_label, "温和");
    assert_eq!(traits[0].id, pt_id);

    // 更新置信度
    storage
        .update_trait_confidence(pt_id, 0.8, 5.0, 0.9)
        .await
        .unwrap();
    // 更新状态
    storage
        .update_trait_status(pt_id, TraitStatus::Deprecated)
        .await
        .unwrap();
}

// =========================================================
// 候选态往返与列表口径
// =========================================================

/// 带主键保存走原地更新：行数不变、业务字段整体覆盖、返回同一 id。
#[tokio::test]
async fn save_trait_with_existing_id_updates_in_place() {
    let storage = setup().await;
    let p = Persona::new(
        "user-0001".into(),
        "用户".into(),
        PersonaKind::User,
        1,
        "local".into(),
    );
    storage.create_persona(&p).await.unwrap();

    let mut pt = PersonalityTrait::new(
        "user-0001".into(),
        TraitLayer::Base,
        "温和".into(),
        "待人温和".into(),
        TraitSource::Inferred,
        0,
    );
    pt.created_at = 1000;
    pt.updated_at = 1000;
    let pt_id = storage.save_trait(&pt).await.unwrap();

    // 同 id 再存：改层 / 标签 / 含义 / 结构化字段 / 置信度 / 状态
    let updated = PersonalityTrait {
        id: pt_id,
        layer: TraitLayer::Primary,
        trait_label: "沉稳".into(),
        meaning: "遇事先听后判断".into(),
        not_meaning: Some("并非沉默寡言".into()),
        trigger: Some("冲突场合".into()),
        suppress: Some("熟悉的小圈子".into()),
        related: Some("与温和互为因果".into()),
        seq: 2,
        source: TraitSource::Event,
        confidence: 0.9,
        evidence: 4.5,
        consistency: 0.8,
        status: TraitStatus::Candidate,
        created_at: 9999,
        updated_at: 2000,
        ..pt.clone()
    };
    let returned = storage.save_trait(&updated).await.unwrap();
    assert_eq!(returned, pt_id, "更新应返回传入的主键");

    let all = storage
        .list_traits_by_persona_all_statuses("user-0001")
        .await
        .unwrap();
    assert_eq!(all.len(), 1, "同 id 保存不应新增行");
    let row = &all[0];
    assert_eq!(row.id, pt_id);
    assert_eq!(row.layer, TraitLayer::Primary, "层应被覆盖");
    assert_eq!(row.trait_label, "沉稳", "标签应被覆盖");
    assert_eq!(row.meaning, "遇事先听后判断", "含义应被覆盖");
    assert_eq!(row.not_meaning.as_deref(), Some("并非沉默寡言"));
    assert_eq!(row.trigger.as_deref(), Some("冲突场合"));
    assert_eq!(row.suppress.as_deref(), Some("熟悉的小圈子"));
    assert_eq!(row.related.as_deref(), Some("与温和互为因果"));
    assert_eq!(row.seq, 2);
    assert_eq!(row.source, TraitSource::Event);
    assert_eq!(row.confidence, 0.9);
    assert_eq!(row.evidence, 4.5);
    assert_eq!(row.consistency, 0.8);
    assert_eq!(row.status, TraitStatus::Candidate, "状态应被覆盖");
    assert_eq!(row.created_at, 1000, "创建时刻保持首次落库值");
    assert_eq!(row.updated_at, 2000, "更新时间随本次保存前移");
}

/// 候选态往返：状态文本可解析回枚举，且不进入活跃列表（注入与展示的取值口径）。
#[tokio::test]
async fn candidate_trait_roundtrip_is_scoped_out_of_active_list() {
    let storage = setup().await;
    let p = Persona::new(
        "user-0001".into(),
        "用户".into(),
        PersonaKind::User,
        1,
        "local".into(),
    );
    storage.create_persona(&p).await.unwrap();

    let mut pt = PersonalityTrait::new(
        "user-0001".into(),
        TraitLayer::Base,
        "温和".into(),
        "待人温和".into(),
        TraitSource::Inferred,
        0,
    );
    pt.confidence = 0.01;
    pt.status = TraitStatus::Candidate;
    let pt_id = storage.save_trait(&pt).await.unwrap();

    let active = storage.list_traits_by_persona("user-0001").await.unwrap();
    assert!(active.is_empty(), "候选条目不进入活跃列表");

    let all = storage
        .list_traits_by_persona_all_statuses("user-0001")
        .await
        .unwrap();
    assert_eq!(all.len(), 1, "全状态列表应包含候选条目");
    assert_eq!(all[0].id, pt_id);
    assert_eq!(
        all[0].status,
        TraitStatus::Candidate,
        "candidate 状态文本应解析回枚举"
    );
}

#[tokio::test]
async fn trait_evidence_crud() {
    let storage = setup().await;
    let p = Persona::new(
        "user-0001".into(),
        "用户".into(),
        PersonaKind::User,
        1,
        "local".into(),
    );
    storage.create_persona(&p).await.unwrap();
    let pt = PersonalityTrait::new(
        "user-0001".into(),
        TraitLayer::Base,
        "温和".into(),
        "待人温和".into(),
        TraitSource::Inferred,
        0,
    );
    let pt_id = storage.save_trait(&pt).await.unwrap();
    let now = now_ms();
    let ev = MemoryEvent::new("user-0001".into(), "事件".into(), "描述".into(), now, now);
    let ev_id = storage.save_event(&ev).await.unwrap();

    let evidence = TraitEvidence::new(pt_id, ev_id, EvidenceDirection::Support, 0.8);
    let evd_id = storage.save_evidence(&evidence).await.unwrap();
    assert!(evd_id > 0);

    let list = storage.list_evidence_by_trait(pt_id).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, evd_id);
    assert_eq!(list[0].trait_id, pt_id);
    assert_eq!(list[0].event_id, ev_id);
}

// =========================================================
// 证据读取的事件时间投影（occurred_at）
// =========================================================

/// 证据读取经 JOIN 填充源事件发生时间；源事件缺失（FK 保护下不可达的防御路径）回退 None。
#[tokio::test]
async fn evidence_read_fills_occurred_at_from_event() {
    let storage = setup().await;
    let p = Persona::new(
        "user-0001".into(),
        "用户".into(),
        PersonaKind::User,
        1,
        "local".into(),
    );
    storage.create_persona(&p).await.unwrap();
    let pt = PersonalityTrait::new(
        "user-0001".into(),
        TraitLayer::Base,
        "温和".into(),
        "待人温和".into(),
        TraitSource::Inferred,
        0,
    );
    let pt_id = storage.save_trait(&pt).await.unwrap();

    // 事件（start 为发生时间基准）
    let ev = MemoryEvent::new("user-0001".into(), "事件".into(), "描述".into(), 7000, 8000);
    let ev_id = storage.save_event(&ev).await.unwrap();
    let evidence = TraitEvidence::new(pt_id, ev_id, EvidenceDirection::Support, 0.8);
    storage.save_evidence(&evidence).await.unwrap();

    let list = storage.list_evidence_by_trait(pt_id).await.unwrap();
    assert_eq!(
        list[0].occurred_at,
        Some(7000),
        "证据 occurred_at 应取源事件 start"
    );

    // ---- 源事件缺失：FK 保护下正常写入不可达，临时关闭外键构造防御路径数据 ----
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&storage.pool)
        .await
        .unwrap();
    let dangling = TraitEvidence::new(pt_id, 999_999, EvidenceDirection::Support, 0.5);
    storage.save_evidence(&dangling).await.unwrap();
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&storage.pool)
        .await
        .unwrap();

    let list2 = storage.list_evidence_by_trait(pt_id).await.unwrap();
    let dangling_back = list2
        .iter()
        .find(|e| e.event_id == 999_999)
        .expect("悬空证据应可读回");
    assert_eq!(
        dangling_back.occurred_at, None,
        "源事件缺失时 occurred_at 为 None"
    );
    assert_eq!(
        dangling_back.occurred_at_or_created(),
        dangling_back.created_at,
        "读取回退登记时间"
    );
}

// =========================================================
// 来源改写（允许推断接管）
// =========================================================

/// Manual → Inferred 来源改写：只改 source，其余字段保持，updated_at 前移。
#[tokio::test]
async fn update_trait_source_rewrites_source_only() {
    let storage = setup().await;
    let p = Persona::new(
        "user-0001".into(),
        "用户".into(),
        PersonaKind::User,
        1,
        "local".into(),
    );
    storage.create_persona(&p).await.unwrap();

    let mut pt = PersonalityTrait::new(
        "user-0001".into(),
        TraitLayer::Base,
        "温和".into(),
        "待人温和".into(),
        TraitSource::Manual,
        0,
    );
    pt.created_at = 1000;
    pt.updated_at = 1000;
    let pt_id = storage.save_trait(&pt).await.unwrap();

    storage
        .update_trait_source(pt_id, TraitSource::Inferred)
        .await
        .unwrap();

    let traits = storage.list_traits_by_persona("user-0001").await.unwrap();
    let row = traits.iter().find(|t| t.id == pt_id).expect("行应存在");
    assert_eq!(row.source, TraitSource::Inferred, "来源应改写为 Inferred");
    assert_eq!(row.trait_label, "温和", "标签保持");
    assert_eq!(row.meaning, "待人温和", "含义保持");
    assert_eq!(row.layer, TraitLayer::Base, "层保持");
    assert_eq!(row.status, TraitStatus::Active, "状态保持");
    assert_eq!(row.created_at, 1000, "创建时间保持");
    assert!(
        row.updated_at >= 1000,
        "改写后 updated_at 应为当前时刻（不早于原值）"
    );
}

// =========================================================
// 画像历史
// =========================================================

/// 画像历史往返：三类动作按时间倒序读回，分类可空、证据增量与人格隔离保持。
#[tokio::test]
async fn trait_history_roundtrip() {
    let storage = setup().await;
    for uid in ["user-0001", "user-0002"] {
        let persona = Persona::new(uid.into(), uid.into(), PersonaKind::User, 1, "local".into());
        storage.create_persona(&persona).await.unwrap();
    }

    let pt = PersonalityTrait::new(
        "user-0001".into(),
        TraitLayer::Base,
        "温和".into(),
        "待人温和".into(),
        TraitSource::Inferred,
        0,
    );
    let pt_id = storage.save_trait(&pt).await.unwrap();

    let added = PersonalityTraitHistory {
        id: 0,
        persona_uid: "user-0001".into(),
        trait_id: pt_id,
        action: TraitHistoryAction::Add,
        layer: TraitLayer::Base,
        category: Some("工作".into()),
        trait_label: "温和".into(),
        status: TraitStatus::Active,
        confidence: 0.6,
        evidence_delta: 1.0,
        created_at: 1_000,
    };
    assert!(
        storage.append_trait_history(&added).await.unwrap() > 0,
        "新增历史应回填主键"
    );

    storage
        .append_trait_history(&PersonalityTraitHistory {
            action: TraitHistoryAction::Update,
            category: None,
            confidence: 0.8,
            evidence_delta: 2.0,
            created_at: 2_000,
            ..added.clone()
        })
        .await
        .unwrap();
    storage
        .append_trait_history(&PersonalityTraitHistory {
            action: TraitHistoryAction::Deprecate,
            category: None,
            status: TraitStatus::Deprecated,
            evidence_delta: 0.0,
            created_at: 3_000,
            ..added.clone()
        })
        .await
        .unwrap();

    // 另一人格的历史不进入目标人格的读取结果
    storage
        .append_trait_history(&PersonalityTraitHistory {
            persona_uid: "user-0002".into(),
            trait_id: 99,
            ..added.clone()
        })
        .await
        .unwrap();

    let rows = repo::traits::list_history_by_persona(&storage.pool, "user-0001")
        .await
        .unwrap();
    assert_eq!(rows.len(), 3, "只返回目标人格的历史");
    assert_eq!(rows[0].action, TraitHistoryAction::Deprecate, "按时间倒序");
    assert_eq!(rows[1].action, TraitHistoryAction::Update);
    assert_eq!(rows[2].action, TraitHistoryAction::Add);
    assert_eq!(rows[2].category.as_deref(), Some("工作"));
    assert_eq!(rows[1].category, None, "无法判定的分类保持 NULL");
    assert_eq!(rows[1].confidence, 0.8);
    assert_eq!(rows[1].evidence_delta, 2.0);
    assert_eq!(rows[0].status, TraitStatus::Deprecated);
    assert_eq!(rows[0].trait_id, pt_id);
    assert!(rows.iter().all(|row| row.persona_uid == "user-0001"));
}
