//! crates/ramaria-memory/src/inference/stats/layer.rs - Ramaria Phase A 分层准入模块
//!
//! 设计特点:
//! - 由分类级统计派生 base / primary / accent 三层准入集合，供 Step 2 Prompt 与后置校验消费。
//! - 层级门槛取自基线工作库的分类级 n_eff 分布：base 取 P75、primary 取 P50、accent 取最小正值。
//! - base 追加效价离散度上限；primary 限定组权重最高的分类。
//! - 同一分类只进一层，优先级 base > primary > accent；未进入任何层者给出可读原因。
//! - 标签到分类的匹配按前缀进行，与画像历史写入同口径。
//! - 纯计算，无 I/O 与副作用。

use ramaria_core::types::TraitLayer;

use super::config::CategoryStats;

// =========================================================
// 准入门槛（3.2 校准值，依据 docs/dev-3.2/test/v32-m3-dist.md）
// =========================================================

/// base 层 n_eff 门槛：基线分类分布 P75 = 0.3302，保留一位小数。
pub const BASE_MIN_N_EFF: f64 = 0.3;
/// primary 层 n_eff 门槛：基线分类分布 P50 = 0.2803，保留一位小数。
pub const PRIMARY_MIN_N_EFF: f64 = 0.3;
/// accent 层 n_eff 门槛：基线分类分布最小正值 0.043448。
pub const ACCENT_MIN_N_EFF: f64 = 0.043;

/// base 层允许的最大加权效价标准差（情绪方向需相对一致）。
pub const BASE_MAX_VALENCE_STD: f64 = 0.5;

// =========================================================
// 准入结构
// =========================================================

/// 进入某一层的分类候选。
///
/// 字段约定:
/// - `category`: 分类名，与 `CategoryStats.category` 一致。
/// - `n_eff`: 校准权重之和。
/// - `group_weight`: 归一化后的全局权重。
/// - `valence_std`: 加权效价标准差。
#[derive(Debug, Clone, Default)]
pub struct LayerCandidate {
    /// 分类名
    pub category: String,
    /// 加权有效样本量
    pub n_eff: f64,
    /// 全局组权重
    pub group_weight: f64,
    /// 加权效价标准差
    pub valence_std: f64,
}

/// 未进入任何层的分类及原因。
#[derive(Debug, Clone, Default)]
pub struct RejectedCategory {
    /// 分类名
    pub category: String,
    /// 可读原因，如 `"n_eff 0.020 < 0.043"`
    pub reason: String,
}

/// Phase A 分层准入结果。
///
/// 职责:
/// - 声明分类可以进入哪些层，Prompt 据此约束候选来源，后置校验据此核验标签层级。
/// - `rejected` 记录未达最低门槛的分类，供 Prompt 提示排除与诊断追溯。
#[derive(Debug, Clone, Default)]
pub struct LayerAdmission {
    /// 允许进入 base 的分类
    pub base: Vec<LayerCandidate>,
    /// 允许进入 primary 的分类
    pub primary: Vec<LayerCandidate>,
    /// 允许进入 accent 的分类
    pub accent: Vec<LayerCandidate>,
    /// 未进入任何层的分类
    pub rejected: Vec<RejectedCategory>,
}

impl LayerAdmission {
    /// 判断集合是否为空（三层均无候选）。
    pub fn is_empty(&self) -> bool {
        self.base.is_empty() && self.primary.is_empty() && self.accent.is_empty()
    }

    /// 返回分类被准入的最高层（base > primary > accent）。
    ///
    /// 说明:
    /// - base 与 primary 允许集合可重叠：同一分类既能产出底色候选，也能产出主色调候选。
    /// - 被拒分类返回 `Accent`：其标签只允许落点缀层，供后置校验降级使用。
    /// - 分类不在任何集合（未出现在本轮统计）时返回 `None`，由调用方保持原层。
    pub fn most_conservative_layer(&self, category: &str) -> Option<TraitLayer> {
        if self.base.iter().any(|c| c.category == category) {
            Some(TraitLayer::Base)
        } else if self.primary.iter().any(|c| c.category == category) {
            Some(TraitLayer::Primary)
        } else if self.accent.iter().any(|c| c.category == category)
            || self.rejected.iter().any(|c| c.category == category)
        {
            Some(TraitLayer::Accent)
        } else {
            None
        }
    }
}

// =========================================================
// 准入计算
// =========================================================

/// 计算分层准入结果。
///
/// 规则:
/// - base: `n_eff >= BASE_MIN_N_EFF` 且 `valence_std <= BASE_MAX_VALENCE_STD`。
/// - primary: 组权重最高的分类，且 `n_eff >= PRIMARY_MIN_N_EFF`；与 base 不互斥。
/// - accent: `n_eff >= ACCENT_MIN_N_EFF` 且未进入 base 或 primary。
/// - 其余分类进入 `rejected`。
///
/// 参数:
/// - `categories`: 分类级统计（`group_weight` 已归一化）。
///
/// 返回:
/// - 三层候选按组权重降序排列；分类为空时返回空准入。
pub fn compute_layer_admission(categories: &[CategoryStats]) -> LayerAdmission {
    let mut admission = LayerAdmission::default();
    if categories.is_empty() {
        return admission;
    }

    let top_category = categories
        .iter()
        .max_by(|a, b| {
            a.group_weight
                .partial_cmp(&b.group_weight)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|c| c.category.as_str());

    for cat in categories {
        let candidate = LayerCandidate {
            category: cat.category.clone(),
            n_eff: cat.n_eff,
            group_weight: cat.group_weight,
            valence_std: cat.valence_std,
        };

        let in_base = cat.n_eff >= BASE_MIN_N_EFF && cat.valence_std <= BASE_MAX_VALENCE_STD;
        let in_primary =
            top_category == Some(cat.category.as_str()) && cat.n_eff >= PRIMARY_MIN_N_EFF;

        if in_base {
            admission.base.push(candidate.clone());
        }
        if in_primary {
            admission.primary.push(candidate.clone());
        }
        if in_base || in_primary {
            continue;
        }
        if cat.n_eff >= ACCENT_MIN_N_EFF {
            admission.accent.push(candidate);
        } else {
            admission.rejected.push(RejectedCategory {
                category: cat.category.clone(),
                reason: format!(
                    "n_eff {:.3} < {:.3}（accent 门槛）",
                    cat.n_eff, ACCENT_MIN_N_EFF
                ),
            });
        }
    }

    sort_candidates(&mut admission.base);
    sort_candidates(&mut admission.primary);
    sort_candidates(&mut admission.accent);
    admission
}

/// 按组权重降序排列候选，权重并列时按分类名升序保证确定性。
fn sort_candidates(candidates: &mut [LayerCandidate]) {
    candidates.sort_by(|a, b| {
        b.group_weight
            .partial_cmp(&a.group_weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.category.cmp(&b.category))
    });
}

// =========================================================
// 标签 → 分类匹配
// =========================================================

/// 按标签前缀匹配 Phase A 分类名。
///
/// 参数:
/// - `categories`: 分类统计列表。
/// - `label`: 待匹配的画像标签。
///
/// 返回:
/// - 前缀命中的分类名；多个分类同时命中时取最长（最具体）者，无命中返回 `None`。
///
/// 说明:
/// - 画像历史写入、差分废弃判定与后置层校准共用本函数，保证分类口径一致。
pub fn match_category<'a>(categories: &'a [CategoryStats], label: &str) -> Option<&'a str> {
    categories
        .iter()
        .filter(|category| !category.category.is_empty() && label.starts_with(&category.category))
        .max_by_key(|category| category.category.len())
        .map(|category| category.category.as_str())
}
