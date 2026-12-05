//! crates/ramaria-memory/src/event/extractor/select.rs - 事件候选选择与展开映射
//!
//! 设计特点:
//! - 候选校验: title/summary 非空，1-based 来源序号映射到本簇 L1，越界丢弃去重
//! - 两段去重: 规范化精确键 + 字符 bigram Jaccard，不按 confidence 设准入门槛
//! - 排序: 来源 L1 数降序 → confidence 降序 → 原始顺序升序，随后按上限截断
//! - 展开映射: 等长按位置对应，否则按规范化标题匹配，缺失候选合成事件走既有构建
//! - 纯计算，无存储/LLM 依赖；仅供父模块 `extractor` 使用

use std::collections::HashSet;

use super::parse::{CandidateJson, ExtractedEventJson};

/// 候选近似去重的字符 bigram Jaccard 阈值。
///
/// 说明:
/// - 精确键去重之后仍可能残留措辞相近的候选（如"项目延期讨论"与"讨论项目延期"）；
/// - 阈值只用于判重，不作为候选准入条件。
const CANDIDATE_DUPLICATE_JACCARD: f64 = 0.85;

// =========================================================
// 数据结构
// =========================================================

/// 通过校验的候选事件。
///
/// 字段约定:
/// - `source_indexes`: 本簇 L1 的 1-based 序号（已去重、已剔除越界值）。
/// - `order`: LLM 输出顺序，仅用于排序末位的稳定裁决。
/// - `key`: 规范化后的标题+摘要，供去重比较。
#[derive(Debug, Clone)]
pub(super) struct CandidateEvent {
    pub(super) title: String,
    pub(super) summary: String,
    pub(super) source_indexes: Vec<usize>,
    pub(super) confidence: f64,
    pub(super) order: usize,
    key: String,
}

/// 候选选择结果（供管线写轨迹与截断统计）。
#[derive(Debug, Default)]
pub(super) struct SelectionOutcome {
    /// 排序并截断后的入选候选（保持 LLM 原始先后之外的既定排序）。
    pub(super) selected: Vec<CandidateEvent>,
    /// LLM 返回的候选总数。
    pub(super) candidate_count: usize,
    /// 校验失败（标题/摘要为空或来源无效）的候选数。
    pub(super) dropped_invalid: usize,
    /// 去重丢弃的候选数。
    pub(super) dropped_duplicate: usize,
    /// 因数量上限未入选的候选数。
    pub(super) dropped_cap: usize,
}

// =========================================================
// 候选选择
// =========================================================

/// 校验、去重、排序并截断候选列表。
///
/// 参数:
/// - `candidates`: LLM 返回的候选列表。
/// - `l1_count`: 本簇 L1 条数，用于裁定 1-based 来源序号是否越界。
/// - `max_events`: 单簇入选上限。
///
/// 返回:
/// - 选择结果与各阶段丢弃计数（供逐簇轨迹与收尾汇总）。
pub(super) fn select_candidates(
    candidates: Vec<CandidateJson>,
    l1_count: usize,
    max_events: usize,
) -> SelectionOutcome {
    let candidate_count = candidates.len();

    // 1. 校验：标题/摘要非空、至少一个有效来源
    let mut valid: Vec<CandidateEvent> = Vec::with_capacity(candidate_count);
    let mut dropped_invalid = 0usize;
    for (order, candidate) in candidates.into_iter().enumerate() {
        match validate_candidate(candidate, order, l1_count) {
            Some(event) => valid.push(event),
            None => dropped_invalid += 1,
        }
    }

    // 2. 去重：精确键优先，残留的近似重复按 bigram Jaccard 判重
    let mut kept: Vec<CandidateEvent> = Vec::with_capacity(valid.len());
    let mut dropped_duplicate = 0usize;
    for candidate in valid {
        if kept
            .iter()
            .any(|existing| is_duplicate(existing, &candidate))
        {
            dropped_duplicate += 1;
        } else {
            kept.push(candidate);
        }
    }

    // 3. 排序：来源数降序 → confidence 降序 → 原始顺序升序
    kept.sort_by(|a, b| {
        b.source_indexes
            .len()
            .cmp(&a.source_indexes.len())
            .then_with(|| b.confidence.total_cmp(&a.confidence))
            .then_with(|| a.order.cmp(&b.order))
    });

    // 4. 截断：上限只限制入选数量，不设质量门槛
    let dropped_cap = kept.len().saturating_sub(max_events);
    kept.truncate(max_events);

    SelectionOutcome {
        selected: kept,
        candidate_count,
        dropped_invalid,
        dropped_duplicate,
        dropped_cap,
    }
}

/// 校验单条候选。
///
/// 返回:
/// - `Some`: 标题/摘要 trim 后非空，且至少一个来源序号落在 `1..=l1_count`。
/// - `None`: 任一必需内容缺失或来源全部越界——调用方计入 `dropped_invalid`。
fn validate_candidate(
    candidate: CandidateJson,
    order: usize,
    l1_count: usize,
) -> Option<CandidateEvent> {
    let title = candidate.title?.trim().to_string();
    let summary = candidate.summary?.trim().to_string();
    if title.is_empty() || summary.is_empty() {
        return None;
    }

    // 1-based 序号 → 本簇 L1；越界丢弃并去重（保持首次出现顺序）
    let mut source_indexes: Vec<usize> = Vec::new();
    for index in candidate.source_l1_indexes {
        if (1..=l1_count).contains(&index) && !source_indexes.contains(&index) {
            source_indexes.push(index);
        }
    }
    if source_indexes.is_empty() {
        return None;
    }

    let key = normalize_text(&format!("{title}{summary}"));
    Some(CandidateEvent {
        title,
        summary,
        source_indexes,
        confidence: candidate.confidence.unwrap_or(0.5).clamp(0.0, 1.0),
        order,
        key,
    })
}

/// 判断候选是否与已保留候选重复。
///
/// 规则:
/// - 规范化精确键相同 → 重复；
/// - 字符 bigram Jaccard ≥ 阈值 → 重复。
fn is_duplicate(existing: &CandidateEvent, candidate: &CandidateEvent) -> bool {
    existing.key == candidate.key
        || bigram_jaccard(&existing.key, &candidate.key) >= CANDIDATE_DUPLICATE_JACCARD
}

/// 归一化文本：仅保留字母数字并做 ASCII 小写。
///
/// 说明:
/// - 去除空白与标点，消除"项目延期讨论"与"项目延期，讨论"这类纯排版差异；
/// - 中文不受大小写影响，英文按 ASCII 小写统一。
fn normalize_text(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// 字符 bigram Jaccard 相似度。
///
/// 任一侧无 bigram（长度不足 2）时返回 0.0，交由精确键裁决。
fn bigram_jaccard(a: &str, b: &str) -> f64 {
    let set_a = char_bigrams(a);
    let set_b = char_bigrams(b);
    if set_a.is_empty() || set_b.is_empty() {
        return 0.0;
    }
    let inter = set_a.intersection(&set_b).count();
    let union = set_a.union(&set_b).count();
    inter as f64 / union as f64
}

/// 取 Unicode 字符二元组集合。
fn char_bigrams(normalized: &str) -> HashSet<String> {
    let chars: Vec<char> = normalized.chars().collect();
    chars
        .windows(2)
        .map(|w| w.iter().collect::<String>())
        .collect()
}

// =========================================================
// 候选块格式化
// =========================================================

/// 格式化候选块，供阶段 2 Prompt 注入。
///
/// 格式:
/// ```text
/// [候选 1] 标题：...
/// 摘要：...
/// 来源 L1：[1]、[3]
/// ```
pub(super) fn format_candidate_block(selected: &[CandidateEvent]) -> String {
    let mut blocks = Vec::with_capacity(selected.len());
    for (position, candidate) in selected.iter().enumerate() {
        let sources: Vec<String> = candidate
            .source_indexes
            .iter()
            .map(|index| format!("[{index}]"))
            .collect();
        blocks.push(format!(
            "[候选 {}] 标题：{}\n摘要：{}\n来源 L1：{}",
            position + 1,
            candidate.title,
            candidate.summary,
            sources.join("、")
        ));
    }
    blocks.join("\n\n")
}

// =========================================================
// 展开结果映射
// =========================================================

/// 把阶段 2 返回的事件映射到选中候选。
///
/// 规则:
/// - 数量一致 → 按位置一一对应，原样返回；
/// - 数量不一致 → 按规范化标题匹配（每个位置最多匹配一次），未匹配的候选
///   用候选骨架合成事件（confidence 取候选值，其余字段由 `build_event` 填默认）。
///
/// 返回:
/// - 与 `selected` 等长、同序的事件 JSON 列表；
/// - 合成事件数（`expansion_fallback`）。
pub(super) fn map_expansion(
    selected: &[CandidateEvent],
    expanded: Vec<ExtractedEventJson>,
) -> (Vec<ExtractedEventJson>, usize) {
    if expanded.len() == selected.len() {
        return (expanded, 0);
    }

    let mut slots: Vec<Option<ExtractedEventJson>> = expanded.into_iter().map(Some).collect();
    let mut matched = vec![false; slots.len()];
    let mut items = Vec::with_capacity(selected.len());
    let mut fallback = 0usize;

    for candidate in selected {
        let target = normalize_text(&candidate.title);
        let mut hit: Option<usize> = None;
        for (position, slot) in slots.iter().enumerate() {
            if matched[position] {
                continue;
            }
            let Some(json) = slot else { continue };
            let Some(title) = json.title.as_deref() else {
                continue;
            };
            if normalize_text(title) == target {
                hit = Some(position);
                break;
            }
        }

        match hit {
            Some(position) => {
                matched[position] = true;
                if let Some(json) = slots[position].take() {
                    items.push(json);
                }
            }
            None => {
                fallback += 1;
                items.push(fallback_event(candidate));
            }
        }
    }

    (items, fallback)
}

/// 用候选骨架合成事件 JSON（字段展开缺失时的兜底）。
///
/// 说明:
/// - 只填 title / summary / confidence；
/// - 其余字段留空，由 `build_event` 按既有默认值补齐（salience=0.5 等）。
fn fallback_event(candidate: &CandidateEvent) -> ExtractedEventJson {
    ExtractedEventJson {
        title: Some(candidate.title.clone()),
        summary: Some(candidate.summary.clone()),
        keywords: None,
        participants: None,
        confidence: Some(candidate.confidence),
        salience: None,
        valence: None,
        presentation: None,
        share: None,
        attitude: None,
        motives: None,
    }
}

// =========================================================
// 测试
// =========================================================

#[cfg(test)]
mod tests;
