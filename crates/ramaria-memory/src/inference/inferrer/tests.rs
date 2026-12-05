//! crates/ramaria-memory/src/inference/inferrer/tests.rs - 三步推断单元测试
//!
//! 设计特点:
//! - 覆盖 Prompt 构建、Mock 推断与后处理差异计算
//! - 使用最小字段集构造 StatsSummary，结果不依赖真实 LLM 与时钟
//! - 断言锁定各层输出与差异动作，行为等价可回归

use super::*;
use crate::inference::stats::{
    CategoryStats, CrossCategoryMetrics, LayerAdmission, LayerCandidate, RejectedCategory,
    RepresentativeEvent, StatsSummary,
};
use ramaria_core::{PersonalityTrait, TraitLayer, TraitSource, TraitStatus};

fn make_test_stats() -> StatsSummary {
    StatsSummary {
        total_events_in: 10,
        total_events_filtered: 8,
        confirmed_count: 8,
        tentative_count: 0,
        discarded_count: 2,
        category_count: 2,
        categories: vec![
            CategoryStats {
                category: "工作".into(),
                event_count: 5,
                n_eff: 3.5,
                valence_mean: 0.6,
                valence_std: 0.3,
                valence_positive_ratio: 0.8,
                share_mean: 0.7,
                share_std: 0.2,
                presentation_objective_ratio: 0.5,
                presentation_subjective_ratio: 0.3,
                presentation_mixed_ratio: 0.2,
                group_weight: 0.6,
            },
            CategoryStats {
                category: "社交".into(),
                event_count: 3,
                n_eff: 1.8,
                valence_mean: -0.2,
                valence_std: 0.5,
                valence_positive_ratio: 0.4,
                share_mean: 0.8,
                share_std: 0.1,
                presentation_objective_ratio: 0.2,
                presentation_subjective_ratio: 0.6,
                presentation_mixed_ratio: 0.2,
                group_weight: 0.4,
            },
        ],
        cross_category: CrossCategoryMetrics {
            emotional_stability: 0.45,
            narrative_consistency: 0.7,
            attitude_contradiction_count: 0,
            share_skewness: 0.1,
            share_kurtosis: -0.5,
        },
        representative_events: vec![RepresentativeEvent {
            title: "项目验收".into(),
            summary: "顺利完成项目验收".into(),
            attitude: Some("对成果感到满意".into()),
            valence: 0.8,
            salience: 0.9,
            category: "工作".into(),
        }],
        motive_stats: Vec::new(),
        layer_admission: LayerAdmission::default(),
    }
}

// ---- Prompt 构建 ----

#[test]
fn build_step1_prompt_is_valid() {
    let stats = make_test_stats();
    let config = InferrerConfig::default();
    let prompt = build_step1_prompt(&stats, &config, None, None);
    assert!(prompt.contains("工作"));
    assert!(prompt.contains("社交"));
    assert!(prompt.contains("n_eff"));
    assert!(prompt.contains("分类统计"));
}

#[test]
fn build_step2_prompt_is_valid() {
    let stats = make_test_stats();
    let _config = InferrerConfig::default();
    let result = mock_infer(&stats, "user-0001");
    let prompt = build_step2_prompt(
        &result.category_signals,
        &stats.cross_category,
        &stats.categories,
        &stats.layer_admission,
    );
    assert!(prompt.contains("base_candidates"));
    assert!(prompt.contains("excluded_categories"));
    assert!(prompt.contains("special处理规则") || prompt.contains("特殊处理"));
    // 三层准入集合为空时，Prompt 给出组权重最高分类的回退规则
    assert!(prompt.contains("若三层允许集合均为空"));
}

#[test]
fn build_step2_prompt_consumes_layer_admission() {
    let stats = make_test_stats();
    let admission = LayerAdmission {
        base: vec![LayerCandidate {
            category: "工作".into(),
            n_eff: 1.5,
            group_weight: 0.6,
            valence_std: 0.2,
        }],
        primary: Vec::new(),
        accent: vec![LayerCandidate {
            category: "社交".into(),
            n_eff: 0.1,
            group_weight: 0.4,
            valence_std: 0.3,
        }],
        rejected: vec![RejectedCategory {
            category: "杂项".into(),
            reason: "n_eff 0.010 < 0.043（accent 门槛）".into(),
        }],
    };
    let result = mock_infer(&stats, "user-0001");
    let prompt = build_step2_prompt(
        &result.category_signals,
        &stats.cross_category,
        &stats.categories,
        &admission,
    );

    assert!(prompt.contains("## Phase A 层准入"));
    assert!(prompt.contains("base 允许分类: 工作"));
    assert!(prompt.contains("primary 允许分类: 无"));
    assert!(prompt.contains("accent 允许分类: 社交"));
    assert!(prompt.contains("被拒分类: 杂项"));
    assert!(prompt.contains("至少产出 1 条"));
}

#[test]
fn build_step3_prompt_is_valid() {
    let stats = make_test_stats();
    let result = mock_infer(&stats, "user-0001");
    let prompt = build_step3_prompt(&result.consistency, &result.category_signals, &stats);
    assert!(prompt.contains("layer"));
    assert!(prompt.contains("trait_label"));
}

// ---- Mock 推断 ----

#[test]
fn mock_infer_generates_signals() {
    let stats = make_test_stats();
    let result = mock_infer(&stats, "user-0001");
    assert_eq!(result.category_signals.len(), 2);
    // 工作分类 n_eff=3.5 < 5，应标记 insufficient_evidence
    let work_signal = result
        .category_signals
        .iter()
        .find(|s| s.category == "工作")
        .unwrap();
    assert!(!work_signal.sufficient_evidence);
    assert!(!work_signal.signal_label.is_empty());
}

#[test]
fn mock_infer_generates_traits() {
    let stats = make_test_stats();
    let result = mock_infer(&stats, "user-0001");
    assert!(!result.traits.is_empty(), "应至少生成 traits");
    // 所有 trait 应有 persona_uid
    for t in &result.traits {
        assert_eq!(t.persona_uid, "user-0001");
    }
}

#[test]
fn mock_infer_empty_stats() {
    let stats = StatsSummary {
        total_events_in: 0,
        total_events_filtered: 0,
        confirmed_count: 0,
        tentative_count: 0,
        discarded_count: 0,
        category_count: 0,
        categories: vec![],
        cross_category: CrossCategoryMetrics {
            emotional_stability: 0.0,
            narrative_consistency: 1.0,
            attitude_contradiction_count: 0,
            share_skewness: 0.0,
            share_kurtosis: 0.0,
        },
        representative_events: vec![],
        motive_stats: Vec::new(),
        layer_admission: LayerAdmission::default(),
    };
    let result = mock_infer(&stats, "user-0001");
    assert!(result.category_signals.is_empty());
    assert!(result.traits.is_empty());
}

// ---- 动机维度 mock 推断 ----

#[test]
fn mock_infer_with_motive_stats_generates_motive_traits() {
    use crate::inference::stats::MotiveStats;

    let mut stats = make_test_stats();
    // 添加两个动机统计条目
    stats.motive_stats = vec![
        MotiveStats {
            motive: "地位维护".into(),
            event_count: 3,
            n_eff: 2.5,
            valence_mean: 0.5,
            valence_std: 0.2,
            valence_positive_ratio: 0.8,
            share_mean: 0.6,
            share_std: 0.2,
            presentation_objective_ratio: 0.3,
            presentation_subjective_ratio: 0.5,
            presentation_mixed_ratio: 0.2,
            avg_salience: 0.7,
        },
        MotiveStats {
            motive: "自主性".into(),
            event_count: 2,
            n_eff: 2.2,
            valence_mean: -0.4,
            valence_std: 0.3,
            valence_positive_ratio: 0.2,
            share_mean: 0.8,
            share_std: 0.1,
            presentation_objective_ratio: 0.1,
            presentation_subjective_ratio: 0.7,
            presentation_mixed_ratio: 0.2,
            avg_salience: 0.6,
        },
    ];

    let result = mock_infer(&stats, "user-0001");
    // 应该包含动机驱动的 accent trait
    let motive_traits: Vec<_> = result
        .traits
        .iter()
        .filter(|t| t.trait_label.contains("动机-"))
        .collect();
    assert!(
        !motive_traits.is_empty(),
        "mock_infer 应在有动机数据时生成动机相关 trait，实际 traits: {:?}",
        result
            .traits
            .iter()
            .map(|t| &t.trait_label)
            .collect::<Vec<_>>()
    );
}

#[test]
fn build_step1_prompt_includes_calibration_preamble() {
    let stats = make_test_stats();
    let config = InferrerConfig::default();
    let prompt = build_step1_prompt(&stats, &config, None, None);
    assert!(prompt.contains("校准权重链"));
    assert!(prompt.contains("confidence_factor"));
    assert!(prompt.contains("tentative 事件"));
    assert!(prompt.contains("分层经验贝叶斯收缩"));
}

#[test]
fn build_step1_prompt_with_motive_text() {
    use crate::inference::stats::MotiveStats;

    let mut stats = make_test_stats();
    stats.motive_stats = vec![MotiveStats {
        motive: "归属".into(),
        event_count: 2,
        n_eff: 1.8,
        valence_mean: 0.3,
        valence_std: 0.2,
        valence_positive_ratio: 0.7,
        share_mean: 0.5,
        share_std: 0.15,
        presentation_objective_ratio: 0.4,
        presentation_subjective_ratio: 0.3,
        presentation_mixed_ratio: 0.3,
        avg_salience: 0.55,
    }];

    let motive_text = format_motive_stats(&stats.motive_stats, 5);
    let prompt = build_step1_prompt(&stats, &InferrerConfig::default(), None, Some(&motive_text));
    assert!(prompt.contains("动机维度统计"));
    assert!(prompt.contains("归属"));
}

// ---- 后处理（差异计算） ----

#[test]
fn compute_diff_new_traits() {
    let stats = make_test_stats();
    let result = mock_infer(&stats, "user-0001");
    let post = post_process_inference(&result, &[], "user-0001", &stats.categories);
    assert!(!post.to_add.is_empty(), "旧画像为空时所有 trait 应新增");
    assert!(post.to_update.is_empty());
    assert!(post.to_deprecate.is_empty());
}

#[test]
fn compute_diff_matching_traits() {
    let stats = make_test_stats();
    let result = mock_infer(&stats, "user-0001");
    let old = result.traits.clone(); // 模拟已有相同 traits
    let post = post_process_inference(&result, &old, "user-0001", &stats.categories);
    // 所有 trait 应被匹配（无 Add），且 Keep ≥ 旧 trait 数（因可能有多层同名 label）
    let add_count = post
        .diffs
        .iter()
        .filter(|d| d.action == DiffAction::Add)
        .count();
    assert_eq!(add_count, 0, "相同 traits 对比不应产生 Add");
    let keep_count = post
        .diffs
        .iter()
        .filter(|d| d.action == DiffAction::Keep)
        .count();
    assert!(keep_count > 0, "应有至少一个 Keep");
}

#[test]
fn compute_diff_accent_deprecation() {
    // 旧 accent 与新结果同层同分类（工作）→ 存在替代，标记废弃
    let now = ramaria_core::types::now_ms();
    let old_accent = PersonalityTrait {
        id: 99,
        persona_uid: "user-0001".into(),
        layer: TraitLayer::Accent,
        trait_label: "工作-过时标签".into(),
        meaning: "旧意义".into(),
        not_meaning: None,
        trigger: Some("旧条件".into()),
        suppress: None,
        related: None,
        seq: 0,
        source: TraitSource::Inferred,
        ref_event_id: None,
        ref_l1_id: None,
        confidence: 0.3,
        evidence: 0.5,
        consistency: 0.3,
        status: TraitStatus::Active,
        created_at: now,
        updated_at: now,
    };

    let stats = make_test_stats();
    let result = mock_infer(&stats, "user-0001");
    let post = post_process_inference(&result, &[old_accent], "user-0001", &stats.categories);
    assert!(post.to_deprecate.contains(&99));
}

/// 同层同分类没有新替代：保持 Active，diffs 记 Keep。
#[test]
fn compute_diff_accent_without_replacement_stays_active() {
    let stats = make_test_stats();
    let old_accent = make_diff_trait(
        99,
        TraitLayer::Accent,
        "工作-过时标签",
        "旧意义",
        TraitSource::Inferred,
    );
    let new_primary = make_diff_trait(
        0,
        TraitLayer::Primary,
        "工作-积极稳定",
        "新含义",
        TraitSource::Inferred,
    );

    let post = compute_trait_diff(
        &[new_primary],
        &[old_accent],
        "user-0001",
        &stats.categories,
    );

    assert!(post.to_deprecate.is_empty(), "无同层替代时不废弃");
    assert!(
        post.diffs
            .iter()
            .any(|d| d.action == DiffAction::Keep && d.old_trait_id == Some(99)),
        "无替代的旧 accent 应记 Keep"
    );
}

/// 同层但跨分类没有新替代：不废弃。
#[test]
fn compute_diff_accent_cross_category_without_replacement_stays_active() {
    let stats = make_test_stats();
    let old_accent = make_diff_trait(
        99,
        TraitLayer::Accent,
        "工作-过时标签",
        "旧意义",
        TraitSource::Inferred,
    );
    let new_accent = make_diff_trait(
        0,
        TraitLayer::Accent,
        "社交-高分享",
        "新含义",
        TraitSource::Inferred,
    );

    let post = compute_trait_diff(&[new_accent], &[old_accent], "user-0001", &stats.categories);

    assert!(post.to_deprecate.is_empty(), "跨分类替代不构成废弃依据");
    assert!(
        post.diffs
            .iter()
            .any(|d| d.action == DiffAction::Keep && d.old_trait_id == Some(99)),
        "跨分类无替代的旧 accent 应记 Keep"
    );
}

// ---- 后处理（Manual 豁免） ----

/// 构造指定层 / 标签 / 含义 / 来源的 trait fixture（id 显式给定）。
fn make_diff_trait(
    id: i64,
    layer: TraitLayer,
    label: &str,
    meaning: &str,
    source: TraitSource,
) -> PersonalityTrait {
    let now = ramaria_core::types::now_ms();
    PersonalityTrait {
        id,
        persona_uid: "user-0001".into(),
        layer,
        trait_label: label.into(),
        meaning: meaning.into(),
        not_meaning: None,
        trigger: None,
        suppress: None,
        related: None,
        seq: 0,
        source,
        ref_event_id: None,
        ref_l1_id: None,
        confidence: 0.5,
        evidence: 1.0,
        consistency: 0.5,
        status: TraitStatus::Active,
        created_at: now,
        updated_at: now,
    }
}

/// Manual 同 label 且含义变化：吸收进 Keep（不推 Update、不重复 Add），留痕含旧 id。
#[test]
fn compute_diff_manual_trait_keeps_instead_of_update() {
    let old = make_diff_trait(7, TraitLayer::Base, "温柔", "待人温和", TraitSource::Manual);
    let new = make_diff_trait(
        0,
        TraitLayer::Base,
        "温柔",
        "对他人保持温柔与耐心",
        TraitSource::Inferred,
    );
    let stats = make_test_stats();
    let post = compute_trait_diff(&[new], &[old], "user-0001", &stats.categories);

    assert!(post.to_update.is_empty(), "Manual 不应进入 to_update");
    assert!(post.to_add.is_empty(), "同 label 应被吸收，不重复新增");
    let keep = post
        .diffs
        .iter()
        .find(|d| d.action == DiffAction::Keep)
        .expect("应含 Keep 豁免留痕");
    assert_eq!(keep.old_trait_id, Some(7));
    assert!(keep.new_trait.is_none(), "Keep 留痕应与既有形态一致");
}

/// Manual accent 未命中新推断：不进入废弃列表，diffs 无 Deprecate。
#[test]
fn compute_diff_manual_accent_not_deprecated() {
    let old = make_diff_trait(
        8,
        TraitLayer::Accent,
        "对昆虫着迷",
        "谈及昆虫兴致高昂",
        TraitSource::Manual,
    );
    let stats = make_test_stats();
    let post = compute_trait_diff(&[], &[old], "user-0001", &stats.categories);

    assert!(post.to_deprecate.is_empty(), "Manual accent 不应被废弃");
    assert!(
        !post.diffs.iter().any(|d| d.action == DiffAction::Deprecate),
        "diffs 不应含 Deprecate 条目"
    );
}

/// 混合场景回归锁定：Manual 记 Keep；同层同分类有替代的 Inferred accent 废弃。
#[test]
fn compute_diff_mixed_manual_keep_and_inferred_deprecate() {
    let manual = make_diff_trait(
        11,
        TraitLayer::Base,
        "温柔",
        "待人温和",
        TraitSource::Manual,
    );
    let inferred_accent = make_diff_trait(
        12,
        TraitLayer::Accent,
        "工作-过时标签",
        "旧意义",
        TraitSource::Inferred,
    );
    let new = make_diff_trait(
        0,
        TraitLayer::Base,
        "温柔",
        "新的含义",
        TraitSource::Inferred,
    );
    let new_accent = make_diff_trait(
        0,
        TraitLayer::Accent,
        "工作-积极稳定",
        "替代含义",
        TraitSource::Inferred,
    );
    let stats = make_test_stats();
    let post = compute_trait_diff(
        &[new, new_accent],
        &[manual, inferred_accent],
        "user-0001",
        &stats.categories,
    );

    assert!(post.to_update.is_empty(), "Manual 不应进入 to_update");
    assert!(
        post.diffs
            .iter()
            .any(|d| d.action == DiffAction::Keep && d.old_trait_id == Some(11)),
        "Manual 应记 Keep 留痕"
    );
    assert!(
        post.to_deprecate.contains(&12),
        "Inferred accent 应照旧废弃"
    );
    assert!(
        post.diffs
            .iter()
            .any(|d| d.action == DiffAction::Deprecate && d.old_trait_id == Some(12)),
        "diffs 应含 Inferred 的 Deprecate 条目"
    );
}

/// 同 label 同时存在生效与候选行：匹配吸收指向生效行，与输入顺序无关。
#[test]
fn compute_diff_prefers_active_row_for_duplicate_label() {
    let mut candidate = make_diff_trait(
        21,
        TraitLayer::Base,
        "温柔",
        "旧含义",
        TraitSource::Inferred,
    );
    candidate.status = TraitStatus::Candidate;
    let active = make_diff_trait(
        20,
        TraitLayer::Base,
        "温柔",
        "旧含义",
        TraitSource::Inferred,
    );
    let new = make_diff_trait(
        0,
        TraitLayer::Base,
        "温柔",
        "新的含义",
        TraitSource::Inferred,
    );
    let stats = make_test_stats();

    // 候选在前、生效在后：不能依赖 HashMap 覆盖顺序
    let post = compute_trait_diff(&[new], &[candidate, active], "user-0001", &stats.categories);

    assert_eq!(post.to_update.len(), 1, "同 label 只应产生一次更新");
    assert_eq!(post.to_update[0].0, 20, "更新目标应为生效行");
    assert!(post.to_add.is_empty(), "同 label 不应重复新增");
    assert!(post.to_deprecate.is_empty(), "候选与生效行都不进入废弃");
}
