//! crates/ramaria-memory/src/prompt/memory_select.rs - 脉络层候选单元与单位字符收益选择
//!
//! 设计特点:
//! - 候选是结构化单元（层类别 / 标识 / 已渲染正文 / 原始分 / 时间），不在格式化文本上用顺序代理分
//! - 分类归一：L1（摘要与原文片段）、L2 事件、脉络行各除以本层最大原始分，避免不同量纲的原始分跨层直比
//! - 排序键为 `normalized / sqrt(计费字符)`；同值按层优先级、原始分、时间、标识依次决胜
//! - 整块取舍：预算不足时跳过该单元继续看后续更小单元，绝不做块内截断
//! - 同标识去重：L1 摘要优先于近期脉络（同一条 L1 的摘要与脉络行只注入一次）
//! - 纯计算：无 I/O、不读配置

use std::cmp::Ordering;

/// 单元正文之外的渲染开销（编号 `N. ` 与换行），计入预算但不计入正文。
const UNIT_RENDER_OVERHEAD_CHARS: usize = 4;

/// 归一化分组标识：L1（摘要 + 原文片段）、L2 事件、脉络行各用一个分母。
const CLASS_L1: u8 = 0;
const CLASS_L2: u8 = 1;
const CLASS_NARRATIVE: u8 = 2;

// =========================================================
// 候选单元
// =========================================================

/// 记忆单元类别。
///
/// 变体:
/// - `L2Event`: L2 事件摘要（召回类，渲染到 `memory_context`）；
/// - `L1Summary`: L1 摘要（召回类，渲染到 `memory_context`）；
/// - `L1Excerpt`: L1 命中区间的原文片段（与 L1 同组归一，渲染到系统提示的原文子段）；
/// - `L2Excerpt`: L2 事件溯源到源 L1 区间的原文片段（与 L2 同组归一，走原文子段）；
/// - `RecentNarrative`: 近期对话脉络行（脉络类，渲染到系统提示的记忆段）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryUnitKind {
    /// L2 事件摘要（召回类）
    L2Event,
    /// L1 摘要（召回类）
    L1Summary,
    /// L1 命中区间的原文片段（L1 量纲，原文通道渲染）
    L1Excerpt,
    /// L2 事件溯源区间的原文片段（L2 量纲，原文通道渲染）
    L2Excerpt,
    /// 近期对话脉络行（脉络类）
    RecentNarrative,
}

impl MemoryUnitKind {
    /// 同分决胜用的层优先级（数值小者优先）：
    /// L2 事件 > L1 摘要 > L1 片段 > L2 片段 > 近期脉络。
    ///
    /// 说明:
    /// - 片段类整体低于摘要类，保证同分时优先注入承载信息更多的摘要；
    /// - L2 片段排在 L1 片段之后，避免事件派生的二手原文挤占源 L1 的原文。
    fn priority(self) -> u8 {
        match self {
            Self::L2Event => 0,
            Self::L1Summary => 1,
            Self::L1Excerpt => 2,
            Self::L2Excerpt => 3,
            Self::RecentNarrative => 4,
        }
    }

    /// 是否属于召回类（L1/L2 摘要，最终以 `[相关记忆]` 文本注入）。
    ///
    /// 返回:
    /// - `true` = 召回类；`false` = 原文片段或近期脉络类。
    pub fn is_recall(self) -> bool {
        matches!(self, Self::L2Event | Self::L1Summary)
    }

    /// 是否为原文片段（走原文通道渲染，不进 `memory_context`）。
    pub fn is_excerpt(self) -> bool {
        matches!(self, Self::L1Excerpt | Self::L2Excerpt)
    }

    /// 归一化分组：L1 摘要与 L1 片段共用 L1 分母；L2 事件与 L2 片段共用 L2 分母；
    /// 脉络行单独一组（片段分数继承对应层级命中，量纲一致）。
    fn class(self) -> u8 {
        match self {
            Self::L1Summary | Self::L1Excerpt => CLASS_L1,
            Self::L2Event | Self::L2Excerpt => CLASS_L2,
            Self::RecentNarrative => CLASS_NARRATIVE,
        }
    }
}

/// 脉络层候选单元。
///
/// 字段约定:
/// - `kind`: 单元类别（决定归一化分组、渲染通道与同分优先级）；
/// - `id`: 单元标识（`L1:{uuid}` / `L2:{id}`；L1 原文片段为 `{L1 命中标识}#excerpt`，
///   近期脉络沿用对应 L1 的标识），去重依据；
/// - `text`: 已渲染正文（L1/L2 含层前缀与分数后缀；脉络行为格式化摘要行）；
/// - `score`: 原始分（召回类取衰减后融合分，脉络类取检索分）；
/// - `created_at`: 单元时间（Unix 毫秒），同分时按时间降序决胜。
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryUnit {
    /// 单元类别
    pub kind: MemoryUnitKind,
    /// 单元标识（去重依据）
    pub id: String,
    /// 已渲染正文
    pub text: String,
    /// 原始分
    pub score: f64,
    /// 单元时间（Unix 毫秒）
    pub created_at: i64,
}

impl MemoryUnit {
    /// 由召回命中构造召回类单元（无 L1 行时的基础格式封装）。
    ///
    /// 说明:
    /// - 与 [`MemoryUnit::from_recall_hit_with_l1`] 等价于 `l1 = None`，
    ///   供不读取 L1 行的调用方沿用；
    /// - L1 命中时正文为 `(L1) 摘要 [score=…]`（不含时段与实体槽位）。
    ///
    /// 参数:
    /// - `hit`: 召回命中（层 / 标识 / 摘要 / 融合分 / 时间）。
    /// - `max_summary_chars`: 摘要字符上限（超限截断并追加省略号）。
    ///
    /// 返回:
    /// - `l1` → `L1Summary`；`l2` 与 `graph` → `L2Event`（图谱实体由 L2 事件派生，
    ///   保留 `graph:` 标识前缀、正文按 `(L2)` 渲染，避免与 L1 混淆）；
    ///   其他未知层返回 `None`（不进候选池）。
    pub fn from_recall_hit(
        hit: &crate::recall::RecallHit,
        max_summary_chars: usize,
    ) -> Option<Self> {
        Self::from_recall_hit_with_l1(hit, None, max_summary_chars)
    }

    /// 由召回命中构造召回类单元（L1 可叠加时段与实体槽位）。
    ///
    /// 参数:
    /// - `hit`: 召回命中（层 / 标识 / 摘要 / 融合分 / 时间）。
    /// - `l1`: L1 行（层为 `l1` 且能取到行时按 L1 专用格式渲染）。
    /// - `max_summary_chars`: 单元字符上限（超限截断并追加省略号）。
    ///
    /// 返回:
    /// - `l1` → `L1Summary`（无 L1 行时回退基础格式）；`l2` 与 `graph` → `L2Event`；
    ///   其他未知层返回 `None`（不进候选池）。
    pub fn from_recall_hit_with_l1(
        hit: &crate::recall::RecallHit,
        l1: Option<&ramaria_core::types::MemoryL1>,
        max_summary_chars: usize,
    ) -> Option<Self> {
        let (kind, render_layer) = match hit.layer.as_str() {
            "l1" => (MemoryUnitKind::L1Summary, "l1"),
            "l2" => (MemoryUnitKind::L2Event, "l2"),
            "graph" => (MemoryUnitKind::L2Event, "l2"),
            _ => return None,
        };
        let text = match (render_layer, l1) {
            ("l1", Some(l1)) => crate::rag::format_l1_memory_unit_text_with_evidence(
                l1.time_period.as_deref(),
                &l1.summary,
                l1.atmosphere.as_deref(),
                l1.context_json.as_deref(),
                l1.evidence_notes.as_deref().unwrap_or(&[]),
                hit.score,
                max_summary_chars,
            ),
            _ => crate::rag::format_memory_unit_text(
                render_layer,
                &hit.text,
                hit.score,
                max_summary_chars,
            ),
        };
        Some(Self {
            kind,
            id: hit.id.clone(),
            text,
            score: hit.score,
            created_at: hit.created_at,
        })
    }
}

/// 选择结果。
///
/// 字段约定:
/// - `units`: 入选单元，按选择顺序（单位字符收益降序）排列；
/// - `used_chars`: 入选单元合计计费字符（正文 + 渲染开销），不含调用方的子段标题。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MemorySelection {
    /// 入选单元（选择顺序）
    pub units: Vec<MemoryUnit>,
    /// 入选单元合计计费字符
    pub used_chars: usize,
}

// =========================================================
// 选择
// =========================================================

/// 按单位字符收益贪心选择脉络层单元。
///
/// 算法:
/// 1. 同标识去重：L1 摘要优先于近期脉络；其余同类保留原始分更高者，仍相同保留先出现者。
/// 2. 分类归一：L1（摘要 + 原文片段）、L2 事件、脉络行各自除以本层最大原始分
///    （本层最大分 <= 0 时该层全为 0）。
/// 3. 排序：`normalized / sqrt(计费字符)` 降序；同值按 L2 事件 > L1 摘要 > L1 片段 >
///    L2 片段 > 近期脉络、原始分降序、`created_at` 降序、`id` 升序决胜。
/// 4. 贪心：放得下则入选并累计；放不下则跳过该单元继续看后续更小单元（不截半）。
///
/// 参数:
/// - `units`: 候选单元（顺序不敏感，仅同分同值时用于"先出现者优先"）。
/// - `budget_chars`: 单元合计计费字符预算；`0` 返回空结果。
///
/// 返回:
/// - 入选单元（选择顺序）与已用计费字符。
pub fn select_memory_units(units: &[MemoryUnit], budget_chars: usize) -> MemorySelection {
    select_memory_units_impl(units, budget_chars, true)
}

/// 归因对照：旧口径把 L1/L2 摘要与片段并入同一个召回分母（仅测试使用）。
#[cfg(test)]
fn select_memory_units_shared_recall(units: &[MemoryUnit], budget_chars: usize) -> MemorySelection {
    select_memory_units_impl(units, budget_chars, false)
}

/// 选择实现；`per_layer` 为 `false` 时退回旧口径（召回类共用一个分母）。
fn select_memory_units_impl(
    units: &[MemoryUnit],
    budget_chars: usize,
    per_layer: bool,
) -> MemorySelection {
    if budget_chars == 0 || units.is_empty() {
        return MemorySelection::default();
    }

    let deduped = dedup_by_id(units);
    let max_l1 = max_score(&deduped, CLASS_L1, per_layer);
    let max_l2 = max_score(&deduped, CLASS_L2, per_layer);
    let max_narrative = max_score(&deduped, CLASS_NARRATIVE, per_layer);

    let mut ranked: Vec<(f64, MemoryUnit)> = deduped
        .into_iter()
        .map(|unit| {
            let max = match class_of(unit.kind, per_layer) {
                CLASS_L1 => max_l1,
                CLASS_L2 => max_l2,
                _ => max_narrative,
            };
            let normalized = if max > 0.0 { unit.score / max } else { 0.0 };
            let chars = render_chars(&unit);
            let ratio = normalized / (chars as f64).sqrt();
            (ratio, unit)
        })
        .collect();

    ranked.sort_by(|(left_ratio, left), (right_ratio, right)| {
        right_ratio
            .partial_cmp(left_ratio)
            .unwrap_or(Ordering::Equal)
            .then_with(|| left.kind.priority().cmp(&right.kind.priority()))
            .then_with(|| {
                right
                    .score
                    .partial_cmp(&left.score)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| right.created_at.cmp(&left.created_at))
            .then_with(|| left.id.cmp(&right.id))
    });

    let mut selected = MemorySelection::default();
    for (_, unit) in ranked {
        let chars = render_chars(&unit);
        if selected.used_chars + chars <= budget_chars {
            selected.used_chars += chars;
            selected.units.push(unit);
        }
    }
    selected
}

/// 归一化分组：`per_layer=false` 时 L1/L2/片段共用召回分母（旧口径）。
fn class_of(kind: MemoryUnitKind, per_layer: bool) -> u8 {
    if per_layer {
        return kind.class();
    }
    if kind.is_recall() || kind.is_excerpt() {
        CLASS_L1
    } else {
        CLASS_NARRATIVE
    }
}

/// 单元计费字符：正文长度 + 渲染开销。
fn render_chars(unit: &MemoryUnit) -> usize {
    unit.text.chars().count() + UNIT_RENDER_OVERHEAD_CHARS
}

/// 同标识去重（保留规则见 [`select_memory_units`]）。
fn dedup_by_id(units: &[MemoryUnit]) -> Vec<MemoryUnit> {
    let mut deduped: Vec<MemoryUnit> = Vec::with_capacity(units.len());
    for unit in units {
        // 空正文（如摘要上限为 0）不参与选择，避免产生只有编号的空行
        if unit.text.trim().is_empty() {
            continue;
        }
        match deduped.iter_mut().find(|existing| existing.id == unit.id) {
            None => deduped.push(unit.clone()),
            Some(existing) => {
                let replace = match (existing.kind, unit.kind) {
                    // 同一条 L1 的摘要与脉络行只注入一次，摘要承载更多信息
                    (MemoryUnitKind::RecentNarrative, MemoryUnitKind::L1Summary) => true,
                    (MemoryUnitKind::L1Summary, MemoryUnitKind::RecentNarrative) => false,
                    _ => unit.score > existing.score,
                };
                if replace {
                    *existing = unit.clone();
                }
            }
        }
    }
    deduped
}

/// 指定分组内的最大原始分（无候选时为 0）。
fn max_score(units: &[MemoryUnit], class: u8, per_layer: bool) -> f64 {
    units
        .iter()
        .filter(|unit| class_of(unit.kind, per_layer) == class)
        .map(|unit| unit.score)
        .fold(0.0, f64::max)
}

// =========================================================
// 单元测试
// =========================================================

#[cfg(test)]
mod tests;
