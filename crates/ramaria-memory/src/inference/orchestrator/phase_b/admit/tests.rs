//! crates/ramaria-memory/src/inference/orchestrator/phase_b/admit/tests.rs - 分层准入后置校验用例
//!
//! 设计特点:
//! - 由 admit.rs 以 #[cfg(test)] mod tests; 收纳，经 use super::* 取用被测函数。
//! - 覆盖层校准、同标签去重、各层上限与级联降级。
//! - 夹具为合成 trait 与准入集合，不依赖存储与 LLM。

use super::*;
use ramaria_core::types::{TraitSource, TraitStatus, now_ms};

use crate::inference::stats::LayerCandidate;

fn candidate(category: &str) -> LayerCandidate {
    LayerCandidate {
        category: category.into(),
        n_eff: 1.0,
        group_weight: 0.1,
        valence_std: 0.2,
    }
}

fn admission_with(base: &[&str], primary: &[&str], accent: &[&str]) -> LayerAdmission {
    LayerAdmission {
        base: base.iter().map(|c| candidate(c)).collect(),
        primary: primary.iter().map(|c| candidate(c)).collect(),
        accent: accent.iter().map(|c| candidate(c)).collect(),
        rejected: Vec::new(),
    }
}

fn trait_with(label: &str, layer: TraitLayer, confidence: f64) -> PersonalityTrait {
    let now = now_ms();
    PersonalityTrait {
        id: 0,
        persona_uid: "user-0001".into(),
        layer,
        trait_label: label.into(),
        meaning: format!("{label} 的含义"),
        not_meaning: None,
        trigger: None,
        suppress: None,
        related: None,
        seq: 0,
        source: TraitSource::Inferred,
        ref_event_id: None,
        ref_l1_id: None,
        confidence,
        evidence: 1.0,
        consistency: 0.5,
        status: TraitStatus::Active,
        created_at: now,
        updated_at: now,
    }
}

// =========================================================
// 结构保底
// =========================================================

#[test]
fn admit_promotes_highest_accent_to_primary() {
    let traits = vec![
        trait_with("温和", TraitLayer::Accent, 0.8),
        trait_with("好奇", TraitLayer::Accent, 0.5),
    ];
    let (out, diag) = admit_traits(traits, &LayerAdmission::default());

    assert!(
        out.iter().all(|t| t.layer != TraitLayer::Base),
        "点缀不能向上充当底色"
    );
    let primary: Vec<_> = out
        .iter()
        .filter(|t| t.layer == TraitLayer::Primary)
        .collect();
    assert_eq!(primary.len(), 1);
    assert_eq!(primary[0].trait_label, "温和", "置信度最高的点缀补位主色调");
    assert_eq!(diag.promoted.len(), 1);
}

#[test]
fn admit_demotes_lowest_base_to_primary() {
    let traits = vec![
        trait_with("尽责", TraitLayer::Base, 0.9),
        trait_with("坚韧", TraitLayer::Base, 0.6),
    ];
    let (out, diag) = admit_traits(traits, &LayerAdmission::default());

    assert_eq!(
        out.iter().filter(|t| t.layer == TraitLayer::Base).count(),
        1
    );
    let primary: Vec<_> = out
        .iter()
        .filter(|t| t.layer == TraitLayer::Primary)
        .collect();
    assert_eq!(primary.len(), 1);
    assert_eq!(primary[0].trait_label, "坚韧", "置信度最低的底色补位主色调");
    assert_eq!(diag.promoted.len(), 1);
}

// =========================================================
// 数量上限与降级
// =========================================================

#[test]
fn admit_demotes_base_overflow_to_primary() {
    let traits = vec![
        trait_with("尽责", TraitLayer::Base, 0.9),
        trait_with("温和", TraitLayer::Base, 0.8),
        trait_with("好奇", TraitLayer::Base, 0.5),
    ];
    let (out, diag) = admit_traits(traits, &LayerAdmission::default());

    assert_eq!(out.len(), 3, "base 超限应降级而不是丢弃");
    let base: Vec<_> = out.iter().filter(|t| t.layer == TraitLayer::Base).collect();
    let primary: Vec<_> = out
        .iter()
        .filter(|t| t.layer == TraitLayer::Primary)
        .collect();
    assert_eq!(base.len(), MAX_BASE_TRAITS);
    assert_eq!(primary.len(), 1);
    assert_eq!(primary[0].trait_label, "好奇", "置信度最低者被降级");

    assert_eq!(diag.per_layer.base.candidates, 3);
    assert_eq!(diag.per_layer.base.admitted, 2);
    assert_eq!(diag.per_layer.base.demoted, 1);
    assert_eq!(diag.per_layer.primary.candidates, 1);
    assert_eq!(diag.per_layer.primary.admitted, 1);
}

#[test]
fn admit_drops_accent_overflow() {
    let traits: Vec<_> = (0..6)
        .map(|i| trait_with(&format!("点缀{i}"), TraitLayer::Accent, 0.5))
        .collect();
    let (out, diag) = admit_traits(traits, &LayerAdmission::default());

    assert_eq!(out.len(), MAX_ACCENT_TRAITS);
    assert_eq!(diag.per_layer.accent.candidates, 6);
    assert_eq!(diag.per_layer.accent.admitted, 3, "一条点缀补位主色调");
    assert_eq!(diag.dropped.len(), 2);
    assert_eq!(diag.promoted.len(), 1);
}

// =========================================================
// 同标签去重
// =========================================================

#[test]
fn admit_keeps_single_most_conservative_layer_per_label() {
    let traits = vec![
        trait_with("尽责", TraitLayer::Accent, 0.9),
        trait_with("尽责", TraitLayer::Base, 0.6),
    ];
    let (out, diag) = admit_traits(traits, &LayerAdmission::default());

    assert_eq!(out.len(), 1);
    assert_eq!(out[0].layer, TraitLayer::Base);
    assert_eq!(diag.per_layer.accent.candidates, 1);
    assert_eq!(diag.per_layer.accent.rejected, 1);
    assert!(
        diag.dropped
            .iter()
            .any(|(label, reason)| label == "尽责" && reason.contains("base")),
        "丢弃原因应指出已保留的更保守层"
    );
}

// =========================================================
// 层校准（按分类准入）
// =========================================================

#[test]
fn admit_demotes_layer_not_permitted_for_category() {
    let admission = admission_with(&[], &[], &["工作"]);
    let traits = vec![trait_with("工作-消极回避", TraitLayer::Base, 0.8)];
    let (out, _) = admit_traits(traits, &admission);

    assert_eq!(out.len(), 1);
    assert_ne!(
        out[0].layer,
        TraitLayer::Base,
        "分类仅获 accent 准入时不得留在 base"
    );
}

#[test]
fn admit_keeps_layer_when_category_unknown() {
    let admission = admission_with(&[], &[], &["工作"]);
    let traits = vec![trait_with("尽责", TraitLayer::Base, 0.8)];
    let (out, _) = admit_traits(traits, &admission);

    assert_eq!(out.len(), 1);
    assert_eq!(
        out[0].layer,
        TraitLayer::Base,
        "标签无法匹配分类时保持原层级"
    );
}
