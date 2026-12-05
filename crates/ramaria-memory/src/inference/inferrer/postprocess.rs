//! crates/ramaria-memory/src/inference/inferrer/postprocess.rs - 推断结果后处理（差异计算）
//!
//! 设计特点:
//! - 将新推断 trait 与已有 trait 逐条比对，产出 Add/Update/Deprecate/Keep
//! - 简化版按 trait_label 精确匹配；接入 embedding 后可替换为语义匹配
//! - 旧 accent trait 只在同层同分类存在新替代时废弃；无替代保持 Active 并记 Keep
//! - Manual 来源 trait 豁免覆盖与废弃：命中同 label 记 Keep（吸收不重复），未命中的 accent 保持 Active
//! - 分类归属按标签前缀匹配 Phase A 分类，与画像历史写入同口径；无法判定分类时不废弃
//! - 纯计算，不写库

use std::collections::{HashMap, HashSet};

use ramaria_core::{PersonalityTrait, TraitLayer, TraitSource, TraitStatus};

use crate::inference::stats::{CategoryStats, match_category};

use super::types::{DiffAction, InferenceResult, PostProcessResult, TraitDiff};

// =========================================================
// 输出后处理
// =========================================================

/// 将新推断的 trait 与已有 trait 做差异比较。
///
/// 策略（简化版——基于 trait_label 精确匹配）:
/// - 新 trait 的 label 在旧 trait 中找不到 → Add
/// - 新 trait 的 label 与旧 trait 匹配但 layer / meaning 变化 → Update（Manual 来源记 Keep 豁免）
/// - 旧 accent trait 未被匹配、且同层同分类存在新替代 → Deprecate（Manual 来源跳过，保持 Active）
/// - 旧 accent trait 未被匹配、但同层同分类没有新替代 → Keep（保持 Active，便于追溯）
/// - 其他 → Keep
///
/// 说明: Manual 来源（手写 / 预设导入）的 trait 参与 label 匹配吸收但不被覆盖也不被废弃，
/// 豁免留痕以 Keep 条目体现在 diffs 中（`new_trait` 为 None，形态与既有 Keep 一致）。
/// 候选态条目参与匹配吸收（可被更新，避免新增重复行），状态不因更新转正：
/// 候选与生效的取舍由置信度下限收敛统一决定，废弃结论仍只作用于生效条目。
/// 同一 label 同时存在生效与候选行时，匹配吸收指向生效行。
///
/// 注意: 接入 embedding 后应替换为语义匹配。
///
/// 参数:
/// - `new_traits`: 新推断的 trait 列表。
/// - `old_traits`: 数据库中已有的 trait 列表。
/// - `persona_uid`: 目标人格标识。
/// - `categories`: Phase A 分类统计，用于判定标签所属分类；分类无法判定时不废弃。
///
/// 返回:
/// - PostProcessResult。
pub fn compute_trait_diff(
    new_traits: &[PersonalityTrait],
    old_traits: &[PersonalityTrait],
    _persona_uid: &str,
    categories: &[CategoryStats],
) -> PostProcessResult {
    let mut to_add = Vec::new();
    let mut to_update = Vec::new();
    let mut to_deprecate = Vec::new();
    let mut diffs = Vec::new();

    // 构建旧 trait 的 label→(id, trait) 映射
    // Manual 参与「匹配吸收」：同 label 的新推断被吸收，防重复新增；
    // 候选条目同样参与匹配：既有候选行被新推断改写，不新增重复行。
    // 同 label 同时存在生效与候选时优先生效行（与输入顺序无关）。
    let mut old_map: HashMap<String, (i64, &PersonalityTrait)> = HashMap::new();
    for t in old_traits
        .iter()
        .filter(|t| t.status == TraitStatus::Active)
    {
        old_map.insert(t.trait_label.clone(), (t.id, t));
    }
    for t in old_traits
        .iter()
        .filter(|t| t.status == TraitStatus::Candidate)
    {
        old_map.entry(t.trait_label.clone()).or_insert((t.id, t));
    }

    let mut old_matched: HashSet<i64> = HashSet::new();

    // 遍历新 trait
    for new_t in new_traits {
        if let Some(&(old_id, old_t)) = old_map.get(&new_t.trait_label) {
            old_matched.insert(old_id);
            if new_t.layer != old_t.layer || new_t.meaning != old_t.meaning {
                if old_t.source == TraitSource::Manual {
                    // Manual 豁免覆盖：记 Keep 留痕，不推 to_update
                    diffs.push(TraitDiff {
                        action: DiffAction::Keep,
                        new_trait: None,
                        old_trait_id: Some(old_id),
                        old_label: Some(old_t.trait_label.clone()),
                    });
                } else {
                    // layer 或 meaning 变化 → Update
                    to_update.push((old_id, new_t.clone()));
                    diffs.push(TraitDiff {
                        action: DiffAction::Update,
                        new_trait: Some(new_t.clone()),
                        old_trait_id: Some(old_id),
                        old_label: Some(old_t.trait_label.clone()),
                    });
                }
            } else {
                // 无变化 → Keep
                diffs.push(TraitDiff {
                    action: DiffAction::Keep,
                    new_trait: None,
                    old_trait_id: Some(old_id),
                    old_label: Some(old_t.trait_label.clone()),
                });
            }
        } else {
            // 新 trait → Add
            to_add.push(new_t.clone());
            diffs.push(TraitDiff {
                action: DiffAction::Add,
                new_trait: Some(new_t.clone()),
                old_trait_id: None,
                old_label: None,
            });
        }
    }

    // 本轮新结果中「同层 + 同分类」的替代集合
    let mut replacements: HashSet<(&'static str, String)> = HashSet::new();
    for new_t in new_traits {
        if let Some(category) = match_category(categories, &new_t.trait_label) {
            replacements.insert((new_t.layer.as_str(), category.to_string()));
        }
    }

    // 未被匹配的旧 accent trait：仅在同层同分类存在新替代时废弃（Manual 来源豁免，保持 Active）
    for old_t in old_traits {
        if old_t.status != TraitStatus::Active
            || old_t.layer != TraitLayer::Accent
            || old_t.source == TraitSource::Manual
            || old_matched.contains(&old_t.id)
        {
            continue;
        }

        let replaced = match_category(categories, &old_t.trait_label)
            .map(|category| replacements.contains(&(old_t.layer.as_str(), category.to_string())))
            .unwrap_or(false);

        if replaced {
            to_deprecate.push(old_t.id);
            diffs.push(TraitDiff {
                action: DiffAction::Deprecate,
                new_trait: None,
                old_trait_id: Some(old_t.id),
                old_label: Some(old_t.trait_label.clone()),
            });
        } else {
            // 无替代或分类无法判定：保持 Active，留 Keep 便于追溯
            diffs.push(TraitDiff {
                action: DiffAction::Keep,
                new_trait: None,
                old_trait_id: Some(old_t.id),
                old_label: Some(old_t.trait_label.clone()),
            });
        }
    }

    PostProcessResult {
        to_add,
        to_update,
        to_deprecate,
        diffs,
    }
}

/// 对推断结果执行后处理。
///
/// 参数:
/// - `result`: 推断结果。
/// - `old_traits`: 已存在的 trait 列表。
/// - `persona_uid`: 目标人格标识。
/// - `categories`: Phase A 分类统计，用于判定标签所属分类。
///
/// 返回:
/// - PostProcessResult。
pub fn post_process_inference(
    result: &InferenceResult,
    old_traits: &[PersonalityTrait],
    persona_uid: &str,
    categories: &[CategoryStats],
) -> PostProcessResult {
    compute_trait_diff(&result.traits, old_traits, persona_uid, categories)
}
