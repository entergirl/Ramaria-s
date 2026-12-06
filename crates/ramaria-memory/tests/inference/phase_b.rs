//! tests/inference/phase_b.rs - Phase B 推断端到端
//!
//! 设计特点:
//! - 由 tests/inference.rs 以 mod phase_b; 收纳，经 use super::* 取用共享夹具与被测项。
//! - 用例为确定性断言，可离线运行。

use super::*;

// =========================================================
// L3 全管线端到端测试
// =========================================================

/// 测试使用 mock LLM 产出 PersonalityTrait 记录并写入 DB。
#[tokio::test]
async fn phase_b_produces_traits_with_mock_llm() {
    let storage = Arc::new(MockStorage::new());
    let multi_llm = MultiStepLlm::new(vec![step1_reply(), step2_reply(), step3_reply()]);
    let stats = make_stats_summary();
    let config = InferrerConfig::default();

    // 推断前 storage 中无 trait
    let before = storage.list_traits_by_persona("rama-0001").await.unwrap();
    assert!(before.is_empty(), "推断前应无 trait");

    // mock 无事件关系 → causal 文本为空，causal_extended_enabled 传 true 与默认一致
    let result = run_phase_b_inference(&multi_llm, &*storage, &stats, "rama-0001", &config, true)
        .await
        .expect("Phase B 应成功完成");

    // 验证推断来源
    assert_eq!(result.source, PhaseBSource::LlmInference);
    // 验证有 trait 被保存（4 个来自 Step 3 JSON）
    assert!(result.traits_saved >= 4, "应至少保存 4 个 trait");
    // 验证无更新（首轮）
    assert_eq!(result.traits_updated, 0);
    // 验证无废弃（首轮）
    assert_eq!(result.traits_deprecated, 0);

    // 验证 storage 中确实有数据
    let saved_traits = storage
        .list_traits_by_persona("rama-0001")
        .await
        .expect("查询 traits 应成功");
    assert!(!saved_traits.is_empty(), "storage 中应有 trait 记录");

    // 验证 trait 属性正确
    let base_trait = saved_traits.iter().find(|t| t.layer == TraitLayer::Base);
    assert!(base_trait.is_some(), "应有底色层 trait");
    assert_eq!(base_trait.unwrap().trait_label, "尽责");

    // 验证置信度初始值
    for t in &saved_traits {
        assert!(t.confidence > 0.0, "trait 置信度应 > 0");
        assert_eq!(t.source, TraitSource::Inferred);
        assert_eq!(t.status, TraitStatus::Active);
        assert_eq!(t.persona_uid, "rama-0001");
    }
}

/// 测试在 LLM 失败时降级至 mock_infer。
#[tokio::test]
async fn phase_b_falls_back_to_mock_infer_on_llm_error() {
    let storage = Arc::new(MockStorage::new());
    // 使用返回错误的 Mock LLM
    let failing_llm = MockFailingLlm::new("connection refused");
    let stats = make_stats_summary();
    let config = InferrerConfig::default();

    // mock 无事件关系 → causal 文本为空，causal_extended_enabled 传 true 与默认一致
    let result = run_phase_b_inference(&failing_llm, &*storage, &stats, "rama-0001", &config, true)
        .await
        .expect("降级到 mock_infer 后应成功完成");

    // 验证推断来源为 MockFallback
    assert_eq!(result.source, PhaseBSource::MockFallback);

    // 验证仍有 trait 被保存（mock_infer 基于统计规则推断）
    assert!(result.traits_saved > 0, "mock_infer 应产出 trait");

    let saved_traits = storage
        .list_traits_by_persona("rama-0001")
        .await
        .expect("查询 traits 应成功");
    assert!(!saved_traits.is_empty());
}

/// 测试增量推断（有旧 traits 时的 diff 更新）。
#[tokio::test]
async fn phase_b_incremental_update_with_existing_traits() {
    let storage = Arc::new(MockStorage::new());

    // 预置旧 trait
    let old_trait = PersonalityTrait {
        id: 0,
        persona_uid: "rama-0001".into(),
        layer: TraitLayer::Base,
        trait_label: "尽责".into(),
        meaning: "旧描述".into(),
        not_meaning: None,
        trigger: None,
        suppress: None,
        related: None,
        seq: 0,
        source: TraitSource::Inferred,
        ref_event_id: None,
        ref_l1_id: None,
        confidence: 0.5,
        evidence: 1.0,
        consistency: 0.5,
        status: TraitStatus::Active,
        created_at: 1000,
        updated_at: 1000,
    };
    storage.add_trait(old_trait);

    let multi_llm = MultiStepLlm::new(vec![step1_reply(), step2_reply(), step3_reply()]);
    let stats = make_stats_summary();
    let config = InferrerConfig::default();

    // mock 无事件关系 → causal 文本为空，causal_extended_enabled 传 true 与默认一致
    let result = run_phase_b_inference(&multi_llm, &*storage, &stats, "rama-0001", &config, true)
        .await
        .expect("增量推断应成功");

    // 验证差异处理：尽责已存在 → keep（不新增）
    // 但新 trait（温和、社交回避、幽默）应新增
    assert!(result.traits_saved > 0, "应有新增 trait");
}

// =========================================================
// Manual 画像豁免与推断接管
// =========================================================

/// 构造预置的「尽责」Manual trait fixture（id 由 mock 存储分配）。
fn manual_jinze_fixture(meaning: &str) -> PersonalityTrait {
    PersonalityTrait {
        id: 0,
        persona_uid: "rama-0001".into(),
        layer: TraitLayer::Base,
        trait_label: "尽责".into(),
        meaning: meaning.into(),
        not_meaning: None,
        trigger: None,
        suppress: None,
        related: None,
        seq: 0,
        source: TraitSource::Manual,
        ref_event_id: None,
        ref_l1_id: None,
        confidence: 0.6,
        evidence: 2.0,
        consistency: 0.7,
        status: TraitStatus::Active,
        created_at: 1000,
        updated_at: 1000,
    }
}

/// Manual 豁免：一轮推断后 Manual 行全字段零变化，同 label 被吸收不重复新增。
#[tokio::test]
async fn phase_b_manual_trait_exempt_from_update() {
    let storage = Arc::new(MockStorage::new());
    let manual_id = storage.add_trait(manual_jinze_fixture("旧描述"));

    let multi_llm = MultiStepLlm::new(vec![step1_reply(), step2_reply(), step3_reply()]);
    let stats = make_stats_summary();
    let config = InferrerConfig::default();

    let result = run_phase_b_inference(&multi_llm, &*storage, &stats, "rama-0001", &config, true)
        .await
        .expect("Phase B 应成功完成");

    assert_eq!(result.traits_updated, 0, "Manual 不应被更新");

    let traits = storage
        .list_traits_by_persona("rama-0001")
        .await
        .expect("查询 traits 应成功");
    let row = traits
        .iter()
        .find(|t| t.id == manual_id)
        .expect("Manual 行应存在");
    assert_eq!(row.meaning, "旧描述", "Manual meaning 零变化");
    assert_eq!(row.source, TraitSource::Manual, "Manual 来源零变化");
    assert_eq!(row.status, TraitStatus::Active, "Manual 状态零变化");
    assert_eq!(row.confidence, 0.6, "Manual 置信度零变化");
    assert_eq!(row.consistency, 0.7, "Manual 一致度零变化");

    let same_label_count = traits.iter().filter(|t| t.trait_label == "尽责").count();
    assert_eq!(same_label_count, 1, "同 label 应被吸收，无重复新增");
}

/// 接管后 Manual 可被推断更新：改写来源 → 下一轮 meaning 被推断值覆盖。
#[tokio::test]
async fn phase_b_manual_trait_updates_after_allow_inference() {
    let storage = Arc::new(MockStorage::new());
    let manual_id = storage.add_trait(manual_jinze_fixture("旧描述"));

    let stats = make_stats_summary();
    let config = InferrerConfig::default();

    // 两轮共用一条脚本队列（每轮消耗 step1/2/3 三条回复）
    let multi_llm = MultiStepLlm::new(vec![
        step1_reply(),
        step2_reply(),
        step3_reply(),
        step1_reply(),
        step2_reply(),
        step3_reply(),
    ]);

    // 第一轮：Manual 豁免，零变化
    let first = run_phase_b_inference(&multi_llm, &*storage, &stats, "rama-0001", &config, true)
        .await
        .expect("第一轮推断应成功");
    assert_eq!(first.traits_updated, 0, "第一轮 Manual 不应被更新");

    let traits = storage
        .list_traits_by_persona("rama-0001")
        .await
        .expect("查询 traits 应成功");
    let row = traits
        .iter()
        .find(|t| t.id == manual_id)
        .expect("Manual 行应存在");
    assert_eq!(row.meaning, "旧描述", "接管前 meaning 零变化");
    assert_eq!(row.source, TraitSource::Manual, "接管前来源保持 Manual");

    // 允许推断接管：Manual → Inferred
    storage
        .update_trait_source(manual_id, TraitSource::Inferred)
        .await
        .expect("接管改写应成功");

    // 第二轮：同 label meaning 变化 → 被更新
    let second = run_phase_b_inference(&multi_llm, &*storage, &stats, "rama-0001", &config, true)
        .await
        .expect("第二轮推断应成功");
    assert_eq!(second.traits_updated, 1, "接管后应被更新");

    let traits = storage
        .list_traits_by_persona("rama-0001")
        .await
        .expect("查询 traits 应成功");
    let row = traits
        .iter()
        .find(|t| t.id == manual_id)
        .expect("接管行应存在");
    assert_eq!(
        row.meaning, "对交给自己的任务有强烈的完成意愿，重视承诺",
        "接管后 meaning 应被推断值覆盖"
    );
    assert_eq!(row.source, TraitSource::Inferred, "接管后来源为 Inferred");
}

/// 测试置信度更新 + 证据链记录。
#[tokio::test]
async fn phase_c_confidence_and_evidence() {
    let storage = Arc::new(MockStorage::new());
    let persona_uid = "rama-0001";

    // 先运行创建 traits
    let multi_llm = MultiStepLlm::new(vec![step1_reply(), step2_reply(), step3_reply()]);
    let stats = make_stats_summary();
    let config = InferrerConfig::default();
    // mock 无事件关系 → causal 文本为空，causal_extended_enabled 传 true 与默认一致
    let phase_b = run_phase_b_inference(&multi_llm, &*storage, &stats, persona_uid, &config, true)
        .await
        .expect("Phase B 应成功");

    // 准备测试事件
    let events = make_test_events(persona_uid);

    // 运行置信度更新
    let confidence_config = ramaria_memory::inference::confidence::ConfidenceConfig::default();
    let drift_config = ramaria_memory::inference::drift::DriftConfig::default();
    let phase_c = run_phase_c_update(
        &confidence_config,
        &drift_config,
        &*storage,
        persona_uid,
        &phase_b.traits,
        &events,
        true, // 首轮推断
    )
    .await
    .expect("Phase C 应成功");

    // 验证置信度更新
    assert!(phase_c.traits_updated > 0, "应有 trait 置信度被更新");

    // 验证证据记录
    assert!(phase_c.evidence_saved > 0, "应有证据记录被保存");

    // 首轮应跳过漂移检测
    assert!(!phase_c.has_significant_drift);

    // 验证 storage 中确有 evidence 记录
    let evidence_count: usize = {
        let saved_traits = storage.list_traits_by_persona(persona_uid).await.unwrap();
        let mut total = 0;
        for t in &saved_traits {
            let ev = storage.list_evidence_by_trait(t.id).await.unwrap();
            total += ev.len();
        }
        total
    };
    assert!(evidence_count > 0, "storage 中应有 evidence 记录");

    // 验证 confidence 已被更新为非默认值
    let updated_traits = storage.list_traits_by_persona(persona_uid).await.unwrap();
    for t in &updated_traits {
        // 有证据更新后 confidence 应不再完全是初始值 0.5
        // 至少 evidence 字段应 > 1.0（有新增证据）
        assert!(t.evidence > 1.0, "evidence 应在 Phase C 后被更新");
    }
}

// =========================================================
// 画像历史写入（Add / Update / Deprecate）
// =========================================================

/// 历史用例的 Step 3 回复：既有「工作-持续投入」换含义（Update）、
/// 新增「社交-外向」（Add）。新 accent 在 primary 为空时被结构保底提层，
/// 旧 accent（社交-温和）在同层同分类已无替代，不应废弃。
const HISTORY_STEP3_JSON: &str = r#"[
    {
        "layer": "base",
        "trait_label": "工作-持续投入",
        "meaning": "对工作保持持续投入并主动承担",
        "not_meaning": null,
        "trigger": null,
        "suppress": null,
        "related": null,
        "seq": 0
    },
    {
        "layer": "accent",
        "trait_label": "社交-外向",
        "meaning": "在熟悉的小圈子里主动发起话题",
        "not_meaning": null,
        "trigger": "小圈子聚会",
        "suppress": "陌生场合",
        "related": null,
        "seq": 0
    }
]"#;

/// Phase B 记录 Add / Update 两类历史（0 废弃）：同层同分类存在新替代才废弃，
/// 本夹具的替代被结构保底提到 primary，旧 accent 保持生效。
#[tokio::test]
async fn phase_b_records_history_for_add_and_update_without_deprecate() {
    use ramaria_storage::SqliteStorage;

    let db = ramaria_testkit::db().await;
    let pool = db.pool().clone();
    let storage = SqliteStorage::new(pool.clone());
    let uid = common::create_persona(&storage, "char-history", "历史").await;

    // 旧条目：可更新的生效条目、保持生效的 accent、以及 Manual 锚点
    let mut update_target = PersonalityTrait::new(
        uid.clone(),
        TraitLayer::Base,
        "工作-持续投入".into(),
        "旧含义".into(),
        TraitSource::Inferred,
        0,
    );
    update_target.evidence = 0.5;
    storage.save_trait(&update_target).await.unwrap();

    let mut stale_accent = PersonalityTrait::new(
        uid.clone(),
        TraitLayer::Accent,
        "社交-温和".into(),
        "待人温和".into(),
        TraitSource::Inferred,
        0,
    );
    stale_accent.evidence = 1.0;
    let stale_id = storage.save_trait(&stale_accent).await.unwrap();

    let mut manual_anchor = PersonalityTrait::new(
        uid.clone(),
        TraitLayer::Accent,
        "社交-幽默".into(),
        "用自嘲化解尴尬".into(),
        TraitSource::Manual,
        1,
    );
    manual_anchor.evidence = 1.0;
    let manual_id = storage.save_trait(&manual_anchor).await.unwrap();

    let llm = MultiStepLlm::new(vec![
        step1_reply(),
        step2_reply(),
        HISTORY_STEP3_JSON.to_string(),
    ]);
    let stats = make_stats_summary();
    let result = run_phase_b_inference(
        &llm,
        &storage,
        &stats,
        &uid,
        &InferrerConfig::default(),
        true,
    )
    .await
    .expect("Phase B 应成功");
    assert_eq!(result.traits_saved, 1, "新标签应写一行");
    assert_eq!(result.traits_updated, 1, "换含义的旧标签应被更新");
    assert_eq!(
        result.traits_deprecated, 0,
        "替代被结构保底提层后不同层，不应废弃旧 accent"
    );

    let rows = ramaria_storage::repo::traits::list_history_by_persona(&pool, &uid)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2, "Add / Update 各写一条历史（无废弃）");

    let action_row = |action: TraitHistoryAction| {
        rows.iter()
            .find(|row| row.action == action)
            .expect("对应动作的历史应存在")
    };

    let added = action_row(TraitHistoryAction::Add);
    assert_eq!(added.category.as_deref(), Some("社交"), "新增历史应有分类");
    assert!(added.evidence_delta > 0.0, "新增历史的证据增量应有值");

    let updated = action_row(TraitHistoryAction::Update);
    assert_eq!(
        updated.trait_label, "工作-持续投入",
        "更新历史指向被改写的标签"
    );
    assert_eq!(
        updated.category.as_deref(),
        Some("工作"),
        "更新历史应有分类"
    );
    assert!(
        updated.evidence_delta > 0.0,
        "更新历史的证据增量应按新旧差值记录"
    );
    assert!(
        !rows
            .iter()
            .any(|row| row.action == TraitHistoryAction::Deprecate),
        "无同层同分类替代时不应写废弃历史"
    );

    // 结构保底：primary 为空时由 accent 置信度最高者补位 → 新标签最终落 primary
    let traits = storage
        .list_traits_by_persona_all_statuses(&uid)
        .await
        .unwrap();
    let promoted = traits
        .iter()
        .find(|t| t.trait_label == "社交-外向")
        .unwrap_or_else(|| panic!("新标签应已落库: {traits:#?}"));
    assert_eq!(
        promoted.layer,
        TraitLayer::Primary,
        "新标签应被结构保底从 accent 补位到 primary"
    );

    // 旧 accent 在同层（accent）已无替代，保持生效
    let stale_row = traits
        .iter()
        .find(|t| t.id == stale_id)
        .expect("旧 accent 行应存在");
    assert_eq!(
        stale_row.status,
        TraitStatus::Active,
        "同层同分类无替代时旧 accent 保持生效"
    );

    // Manual 未命中：状态保持生效，且不写废弃历史
    let manual_row = traits
        .iter()
        .find(|t| t.id == manual_id)
        .expect("Manual 行应存在");
    assert_eq!(
        manual_row.status,
        TraitStatus::Active,
        "Manual 条目保持生效"
    );
    assert!(
        !rows
            .iter()
            .any(|row| row.action == TraitHistoryAction::Deprecate && row.trait_id == manual_id),
        "Manual 不应产生废弃历史"
    );
}

// =========================================================
// 候选生命周期与行数收敛
// =========================================================

/// 低置信度的同标签 Step 3 回复：更新后仍低于置信度下限。
const LOW_CONF_STEP3_JSON: &str = r#"[
    {
        "layer": "base",
        "trait_label": "工作-持续投入",
        "meaning": "对工作保持持续投入并主动承担",
        "not_meaning": null,
        "trigger": null,
        "suppress": null,
        "related": null,
        "seq": 0,
        "confidence": 0.01
    }
]"#;

/// 生效条目同 label 再次命中：原地改写该行，行数不增。
#[tokio::test]
async fn phase_b_update_keeps_single_row_per_label() {
    use ramaria_storage::SqliteStorage;

    let storage: SqliteStorage = common::mem_storage().await;
    let uid = common::create_persona(&storage, "char-dedup", "去重").await;

    let mut old = PersonalityTrait::new(
        uid.clone(),
        TraitLayer::Base,
        "工作-持续投入".into(),
        "旧含义".into(),
        TraitSource::Inferred,
        0,
    );
    old.confidence = 0.5;
    let old_id = storage.save_trait(&old).await.unwrap();

    let llm = MultiStepLlm::new(vec![
        step1_reply(),
        step2_reply(),
        HISTORY_STEP3_JSON.to_string(),
    ]);
    let stats = make_stats_summary();
    let result = run_phase_b_inference(
        &llm,
        &storage,
        &stats,
        &uid,
        &InferrerConfig::default(),
        true,
    )
    .await
    .expect("Phase B 应成功");
    assert_eq!(result.traits_updated, 1, "同 label 换含义应更新");

    let all = storage
        .list_traits_by_persona_all_statuses(&uid)
        .await
        .unwrap();
    let rows: Vec<_> = all
        .iter()
        .filter(|t| t.trait_label == "工作-持续投入")
        .collect();
    assert_eq!(rows.len(), 1, "同 label 更新应原地改写，不新增行");
    assert_eq!(rows[0].id, old_id, "更新应复用旧行主键");
    assert_eq!(
        rows[0].meaning, "对工作保持持续投入并主动承担",
        "含义应被推断值覆盖"
    );
}

/// 候选同 label 再次命中且置信度仍低于下限：更新后保持候选，不写废弃历史。
#[tokio::test]
async fn phase_b_candidate_stays_candidate_below_floor() {
    use ramaria_storage::SqliteStorage;

    let db = ramaria_testkit::db().await;
    let pool = db.pool().clone();
    let storage = SqliteStorage::new(pool.clone());
    let uid = common::create_persona(&storage, "char-candidate", "候选").await;

    let mut old = PersonalityTrait::new(
        uid.clone(),
        TraitLayer::Base,
        "工作-持续投入".into(),
        "旧含义".into(),
        TraitSource::Inferred,
        0,
    );
    old.confidence = 0.01;
    old.status = TraitStatus::Candidate;
    let old_id = storage.save_trait(&old).await.unwrap();

    let llm = MultiStepLlm::new(vec![
        step1_reply(),
        step2_reply(),
        LOW_CONF_STEP3_JSON.to_string(),
    ]);
    let stats = make_stats_summary();
    let result = run_phase_b_inference(
        &llm,
        &storage,
        &stats,
        &uid,
        &InferrerConfig::default(),
        true,
    )
    .await
    .expect("Phase B 应成功");
    assert_eq!(result.traits_deprecated, 0, "候选不进入废弃");

    // 置信度下限收敛：仍低于下限 → 维持候选
    let (_, candidate) = apply_confidence_floor(&storage, &uid).await.unwrap();
    assert!(candidate > 0, "收敛后应仍有候选条目");

    let all = storage
        .list_traits_by_persona_all_statuses(&uid)
        .await
        .unwrap();
    let rows: Vec<_> = all
        .iter()
        .filter(|t| t.trait_label == "工作-持续投入")
        .collect();
    assert_eq!(rows.len(), 1, "候选更新应原地改写，不新增行");
    assert_eq!(rows[0].id, old_id, "更新应复用旧行主键");
    assert_eq!(
        rows[0].status,
        TraitStatus::Candidate,
        "低于下限的更新不转正"
    );

    let history = ramaria_storage::repo::traits::list_history_by_persona(&pool, &uid)
        .await
        .unwrap();
    assert!(
        !history
            .iter()
            .any(|row| row.action == TraitHistoryAction::Deprecate),
        "候选不应产生废弃历史"
    );
}
