//! crates/ramaria-memory/src/inference/stats/tests/layer.rs - 分层准入用例
//!
//! 设计特点:
//! - 由 stats/tests/mod.rs 收纳，经 use super::* 取用统计模块公共 API。
//! - 覆盖三层准入产出、全部低于门槛时的被拒原因与空集合。
//! - 夹具为合成 CategoryStats，不依赖事件与存储。

use super::*;
use ramaria_core::types::TraitLayer;

fn category(name: &str, n_eff: f64, valence_std: f64, group_weight: f64) -> CategoryStats {
    CategoryStats {
        category: name.into(),
        event_count: 1,
        n_eff,
        valence_mean: 0.1,
        valence_std,
        valence_positive_ratio: 0.5,
        share_mean: 0.5,
        share_std: 0.1,
        presentation_objective_ratio: 0.3,
        presentation_subjective_ratio: 0.4,
        presentation_mixed_ratio: 0.3,
        group_weight,
    }
}

// =========================================================
// 三层准入
// =========================================================

#[test]
fn layer_admission_populates_three_layers() {
    let categories = vec![
        // 权重最高但效价离散度超限 → primary
        category("工作", 2.0, 0.7, 0.5),
        // 满足 base 门槛与离散度上限 → base
        category("家庭", 1.0, 0.3, 0.3),
        // 未达 base 门槛但达到 accent 门槛 → accent
        category("社交", 0.1, 0.2, 0.15),
        // 低于 accent 门槛 → rejected
        category("杂项", 0.01, 0.2, 0.05),
    ];

    let admission = compute_layer_admission(&categories);

    assert_eq!(admission.base.len(), 1);
    assert_eq!(admission.base[0].category, "家庭");
    assert_eq!(admission.primary.len(), 1);
    assert_eq!(admission.primary[0].category, "工作");
    assert_eq!(admission.accent.len(), 1);
    assert_eq!(admission.accent[0].category, "社交");
    assert_eq!(admission.rejected.len(), 1);
    assert_eq!(admission.rejected[0].category, "杂项");
    assert!(
        admission.rejected[0].reason.contains("n_eff"),
        "被拒原因应包含实际 n_eff 与门槛"
    );
    assert!(!admission.is_empty());
}

#[test]
fn layer_admission_all_rejected_below_thresholds() {
    let categories = vec![
        category("工作", 0.001, 0.2, 0.6),
        category("家庭", 0.002, 0.2, 0.4),
    ];

    let admission = compute_layer_admission(&categories);

    assert!(admission.is_empty(), "全部低于 accent 门槛时三层为空");
    assert_eq!(admission.rejected.len(), 2);
}

#[test]
fn layer_admission_top_category_enters_base_and_primary() {
    let categories = vec![
        category("工作", 2.0, 0.3, 0.7),
        category("家庭", 1.0, 0.3, 0.3),
    ];

    let admission = compute_layer_admission(&categories);

    assert_eq!(
        admission.base.len(),
        2,
        "两个分类都满足 base 门槛与离散度上限"
    );
    assert_eq!(
        admission.primary.len(),
        1,
        "最高权重分类可同时产出主色调候选"
    );
    assert_eq!(admission.primary[0].category, "工作");
}

#[test]
fn rejected_category_is_permitted_only_as_accent() {
    let categories = vec![category("杂项", 0.01, 0.2, 0.05)];
    let admission = compute_layer_admission(&categories);

    assert_eq!(admission.rejected.len(), 1);
    assert_eq!(
        admission.most_conservative_layer("杂项"),
        Some(TraitLayer::Accent),
        "被拒分类的标签只允许落点缀层"
    );
    assert_eq!(admission.most_conservative_layer("未出现"), None);
}

// =========================================================
// 标签 → 分类匹配
// =========================================================

#[test]
fn match_category_uses_label_prefix() {
    let categories = vec![
        category("工作", 1.0, 0.2, 0.6),
        category("工作压力", 1.0, 0.2, 0.3),
        category("家庭", 1.0, 0.2, 0.1),
    ];

    assert_eq!(match_category(&categories, "工作-积极稳定"), Some("工作"));
    assert_eq!(
        match_category(&categories, "工作压力-焦虑"),
        Some("工作压力"),
        "多个分类同时命中时取最长前缀"
    );
    assert_eq!(match_category(&categories, "尽责"), None);
}
