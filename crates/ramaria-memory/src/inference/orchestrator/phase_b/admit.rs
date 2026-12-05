//! crates/ramaria-memory/src/inference/orchestrator/phase_b/admit.rs - Phase B 分层准入后置校验
//!
//! 设计特点:
//! - 校验 LLM 产出的 trait 层级与 Phase A 准入结果一致，并约束各层数量上限。
//! - 层级只降不升：分类允许的最保守层比当前层更宽松时才降级，避免主动升级结论。
//! - 同一 trait_label 只保留最保守的一层；同层重复保留置信度最高者。
//! - 超限降级 base → primary → accent 级联，accent 超限直接丢弃。
//! - 输出诊断计数与丢弃原因，供日志追溯，不记录事件原文。
//! - 纯内存整理，无 I/O。

use std::collections::HashMap;

use ramaria_core::types::{PersonalityTrait, TraitLayer};

use crate::inference::stats::LayerAdmission;

// =========================================================
// 数量上限
// =========================================================

/// base 层保留上限（典型数量 2–3 条，取保守下界）。
pub const MAX_BASE_TRAITS: usize = 2;
/// primary 层保留上限（典型数量 1–2 条）。
pub const MAX_PRIMARY_TRAITS: usize = 2;
/// accent 层保留上限（典型数量 2–4 条）。
pub const MAX_ACCENT_TRAITS: usize = 4;

// =========================================================
// 诊断结构
// =========================================================

/// 单层准入计数。
///
/// 字段约定:
/// - `candidates`: 进入该层待筛除的条目数（含从上一层降入的条目）。
/// - `admitted`: 最终保留在该层的条数。
/// - `rejected`: 在该层被丢弃的条数（同标签已保留更保守层、accent 超限）。
/// - `demoted`: 因超限被降级到下一层的条数。
/// - 恒满足 `candidates = admitted + rejected + demoted`。
#[derive(Debug, Clone, Default)]
pub struct LayerStat {
    /// 进入该层的候选数
    pub candidates: usize,
    /// 该层最终保留数
    pub admitted: usize,
    /// 该层被丢弃数
    pub rejected: usize,
    /// 该层被降级数
    pub demoted: usize,
}

/// 三层准入计数。
#[derive(Debug, Clone, Default)]
pub struct PerLayerStats {
    /// base 层计数
    pub base: LayerStat,
    /// primary 层计数
    pub primary: LayerStat,
    /// accent 层计数
    pub accent: LayerStat,
}

/// 分层准入诊断。
///
/// 字段约定:
/// - `per_layer`: 三层各自的候选/保留/丢弃/降级计数。
/// - `dropped`: 被丢弃条目的标签与原因（不含事件原文）。
/// - `promoted`: 结构保底提升的标签与原因（三层中某层为空时从相邻层补一条）。
#[derive(Debug, Clone, Default)]
pub struct LayerAdmissionDiagnostics {
    /// 三层计数
    pub per_layer: PerLayerStats,
    /// 被丢弃的标签与原因
    pub dropped: Vec<(String, String)>,
    /// 结构保底提升的标签与原因
    pub promoted: Vec<(String, String)>,
}

// =========================================================
// 准入整理
// =========================================================

/// 按层级保守程度排序：base 最保守，accent 最宽松。
fn rank(layer: TraitLayer) -> usize {
    match layer {
        TraitLayer::Base => 0,
        TraitLayer::Primary => 1,
        // TraitLayer 为非穷尽枚举，未知层按最宽松处理
        _ => 2,
    }
}

fn next_layer(layer: TraitLayer) -> Option<TraitLayer> {
    match layer {
        TraitLayer::Base => Some(TraitLayer::Primary),
        TraitLayer::Primary => Some(TraitLayer::Accent),
        _ => None,
    }
}

fn layer_cap(layer: TraitLayer) -> usize {
    match layer {
        TraitLayer::Base => MAX_BASE_TRAITS,
        TraitLayer::Primary => MAX_PRIMARY_TRAITS,
        _ => MAX_ACCENT_TRAITS,
    }
}

fn stat_mut(diag: &mut LayerAdmissionDiagnostics, layer: TraitLayer) -> &mut LayerStat {
    match layer {
        TraitLayer::Base => &mut diag.per_layer.base,
        TraitLayer::Primary => &mut diag.per_layer.primary,
        _ => &mut diag.per_layer.accent,
    }
}

/// 从池中取置信度最高者。
fn take_highest(pool: &mut Vec<usize>, confidences: &[f64]) -> Option<usize> {
    if pool.is_empty() {
        return None;
    }
    let idx = *pool
        .iter()
        .max_by(|&&a, &&b| {
            confidences[a]
                .partial_cmp(&confidences[b])
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.cmp(&a))
        })
        .expect("池非空");
    pool.retain(|&i| i != idx);
    Some(idx)
}

/// 从池中取置信度最低者（用于结构保底降级）。
fn take_lowest(pool: &mut Vec<usize>, confidences: &[f64]) -> Option<usize> {
    if pool.is_empty() {
        return None;
    }
    let idx = *pool
        .iter()
        .min_by(|&&a, &&b| {
            confidences[a]
                .partial_cmp(&confidences[b])
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.cmp(&b))
        })
        .expect("池非空");
    pool.retain(|&i| i != idx);
    Some(idx)
}

/// 按标签前缀在准入集合中查找分类名（含被拒分类）。
fn find_admitted_category<'a>(admission: &'a LayerAdmission, label: &str) -> Option<&'a str> {
    admission
        .base
        .iter()
        .chain(admission.primary.iter())
        .chain(admission.accent.iter())
        .map(|c| c.category.as_str())
        .chain(admission.rejected.iter().map(|r| r.category.as_str()))
        .filter(|category| !category.is_empty() && label.starts_with(category))
        .max_by_key(|category| category.len())
}

/// 解析 trait 的最终层级：不升级，仅在分类允许更宽松的层时降级。
fn resolve_layer(admission: &LayerAdmission, label: &str, current: TraitLayer) -> TraitLayer {
    let Some(category) = find_admitted_category(admission, label) else {
        return current;
    };
    let Some(permitted) = admission.most_conservative_layer(category) else {
        // 分类被拒：无法判定更合适的层，保持原层级
        return current;
    };
    if rank(permitted) > rank(current) {
        permitted
    } else {
        current
    }
}

/// 按准入结果整理 trait：层校准 → 标签去重 → 数量上限 → 级联降级。
///
/// 参数:
/// - `traits`: LLM 或 mock 产出的 trait 列表（顺序即原始产序）。
/// - `admission`: Phase A 分层准入结果。
///
/// 返回:
/// - 整理后的 trait 列表（保持原始相对顺序）与诊断计数。
pub(super) fn admit_traits(
    traits: Vec<PersonalityTrait>,
    admission: &LayerAdmission,
) -> (Vec<PersonalityTrait>, LayerAdmissionDiagnostics) {
    let mut diag = LayerAdmissionDiagnostics::default();
    if traits.is_empty() {
        return (traits, diag);
    }

    // ---- 1. 层校准 ----
    let mut labels: Vec<String> = Vec::with_capacity(traits.len());
    let mut layers: Vec<TraitLayer> = Vec::with_capacity(traits.len());
    let mut confidences: Vec<f64> = Vec::with_capacity(traits.len());
    let mut trait_list: Vec<PersonalityTrait> = Vec::with_capacity(traits.len());
    for t in traits {
        layers.push(resolve_layer(admission, &t.trait_label, t.layer));
        labels.push(t.trait_label.clone());
        confidences.push(t.confidence);
        trait_list.push(t);
    }

    // ---- 2. 同标签去重（保留最保守层；同层保留置信度最高者） ----
    let mut order: Vec<usize> = (0..trait_list.len()).collect();
    order.sort_by(|&a, &b| {
        rank(layers[a])
            .cmp(&rank(layers[b]))
            .then_with(|| {
                confidences[b]
                    .partial_cmp(&confidences[a])
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.cmp(&b))
    });

    let mut active = vec![true; trait_list.len()];
    let mut kept: HashMap<&str, TraitLayer> = HashMap::new();
    for idx in order {
        if let Some(existing) = kept.get(labels[idx].as_str()) {
            active[idx] = false;
            diag.dropped.push((
                labels[idx].clone(),
                format!("同标签已在 {} 层保留", existing.as_str()),
            ));
        } else {
            kept.insert(labels[idx].as_str(), layers[idx]);
        }
    }

    // ---- 3. 分层数量上限（base → primary → accent 级联降级） ----
    // 候选数在层校准后立即记账，保证 candidates = admitted + rejected + demoted。
    for layer in &layers {
        stat_mut(&mut diag, *layer).candidates += 1;
    }

    let mut pools: [Vec<usize>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (idx, active_flag) in active.iter().enumerate() {
        if *active_flag {
            pools[rank(layers[idx])].push(idx);
        }
    }

    for layer in [TraitLayer::Base, TraitLayer::Primary] {
        let slot = rank(layer);
        pools[slot].sort_by(|&a, &b| {
            confidences[b]
                .partial_cmp(&confidences[a])
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.cmp(&b))
        });
        let cap = layer_cap(layer);
        if pools[slot].len() <= cap {
            continue;
        }
        let overflow = pools[slot].split_off(cap);
        let target = next_layer(layer).expect("base/primary 存在下一层");
        for idx in overflow {
            layers[idx] = target;
            stat_mut(&mut diag, layer).demoted += 1;
            stat_mut(&mut diag, target).candidates += 1;
            pools[rank(target)].push(idx);
        }
    }

    // accent 超限：按置信度保留前 N 条，其余丢弃
    pools[2].sort_by(|&a, &b| {
        confidences[b]
            .partial_cmp(&confidences[a])
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.cmp(&b))
    });
    let cap = MAX_ACCENT_TRAITS;
    if pools[2].len() > cap {
        for idx in pools[2].split_off(cap) {
            active[idx] = false;
            diag.dropped
                .push((labels[idx].clone(), format!("accent 层超出上限 {cap}")));
        }
    }

    // ---- 3.5 结构保底 ----
    // 主色调为空时补一条：底色有富余（≥2）取置信度最低者降级，否则由点缀层
    // 置信度最高者补位。底色为空不补（点缀不能充当底色），由三层准入如实记录。
    if pools[1].is_empty() {
        let picked = if pools[0].len() >= 2 {
            take_lowest(&mut pools[0], &confidences)
        } else if !pools[2].is_empty() {
            take_highest(&mut pools[2], &confidences)
        } else {
            None
        };
        if let Some(idx) = picked {
            let from = layers[idx];
            layers[idx] = TraitLayer::Primary;
            diag.promoted.push((
                labels[idx].clone(),
                format!("primary 层为空，从 {} 结构保底补位", from.as_str()),
            ));
            pools[1].push(idx);
        }
    }

    // ---- 4. 计数与输出 ----
    for (idx, active_flag) in active.iter().enumerate() {
        if *active_flag {
            stat_mut(&mut diag, layers[idx]).admitted += 1;
        }
    }
    for layer in [TraitLayer::Base, TraitLayer::Primary, TraitLayer::Accent] {
        let stat = stat_mut(&mut diag, layer);
        stat.rejected = stat.candidates.saturating_sub(stat.admitted + stat.demoted);
    }

    let mut out = Vec::with_capacity(trait_list.len());
    for (idx, mut t) in trait_list.into_iter().enumerate() {
        if !active[idx] {
            continue;
        }
        t.layer = layers[idx];
        out.push(t);
    }

    (out, diag)
}

#[cfg(test)]
mod tests;
