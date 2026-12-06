//! crates/ramaria-memory/src/rag.rs — Persona-Aware RAG（检索增强生成）
//!
//! 设计特点:
//! - 在 retriever 的结果上叠加 Persona-Aware 过滤逻辑
//! - rama 类型 persona 拥有全量检索权（不按 share 过滤）
//! - user/char/anim 等类型按 share 阈值过滤敏感内容
//! - 输出格式化上下文文本，直接注入 System Prompt Block C
//! - 纯计算模块，零 I/O，不依赖数据库或异步运行时
//!
//! Persona-Aware 过滤规则:
//! - rama（助手自身）: share 不设阈值，全量检索（用户数据不暴露给第三方时）
//! - user（用户画像查询）: share >= 0.3（过滤高私密事件）
//! - char/anim/oc/hist: share >= 0.5（角色只能看到较公开的信息）
//!
//! 上下文格式化（对接 5-Block System Prompt）:
//! - Block C (记忆上下文): 2-3 段 L1+L2 格式化文字
//! - L1 行可叠加时段与实体槽位（实体来自 `memory_l1.context_json`，缺失时回退基础格式）

use serde::Deserialize;

use crate::retriever::SearchResult;
use ramaria_core::config::RetrievalConfig;
use ramaria_core::types::{EvidenceNote, PersonaKind};

// =========================================================
// 配置
// =========================================================

/// RAG 配置。
#[derive(Debug, Clone)]
pub struct RagConfig {
    /// 是否启用 Persona-Aware 过滤
    pub persona_aware: bool,
    /// user 类型的最低 share 阈值（默认 0.3）
    pub share_threshold_user: f64,
    /// char/anim/oc/hist 类型的最低 share 阈值（默认 0.5）
    pub share_threshold_char: f64,
    /// rama 类型的最低 share 阈值（默认 0.0，即全量）
    pub share_threshold_rama: f64,
    /// 输出的最大记忆条目数
    pub max_memories: usize,
    /// 单条记忆摘要的最大字符数
    pub max_summary_chars: usize,
    /// 是否包含图谱实体
    pub include_graph_entities: bool,
}

impl Default for RagConfig {
    fn default() -> Self {
        Self {
            persona_aware: true,
            share_threshold_user: 0.3,
            share_threshold_char: 0.5,
            share_threshold_rama: 0.0,
            max_memories: 5,
            max_summary_chars: 120,
            include_graph_entities: true,
        }
    }
}

impl RagConfig {
    /// 从 core 检索配置（`[retrieval]` 组）组装摘要路 RAG 格式化配置。
    ///
    /// 说明:
    /// - 映射 `rag_*` 系列字段；`persona_aware` 未暴露为配置键，恒为默认开启
    ///   （与上一版本 `RagConfig::default()` 行为一致）。
    /// - 除 `max_memories`（默认档取 3.2 检索基线 20）外，默认配置与
    ///   `RagConfig::default()` 逐字段一致。
    ///
    /// 参数:
    /// - `core`: ramaria-core 的摘要路检索配置。
    ///
    /// 返回:
    /// - 供 Persona-Aware 过滤与上下文格式化使用的 `RagConfig`。
    ///
    /// 说明:
    /// - `rag_max_memories == 0`（自动）时取分层条数之和并钳制到 4–20；
    ///   分层条数也为 0（未经服务层估算的直接调用）时回退 5，
    ///   保证直接调用 `assemble_recall` 的路径不会因 0 输出空上下文。
    pub fn from_retrieval_config(core: &RetrievalConfig) -> Self {
        let max_memories = if core.rag_max_memories > 0 {
            core.rag_max_memories as usize
        } else {
            match core.l1_retrieve_top_k as usize + core.l2_retrieve_top_k as usize {
                0 => 5,
                total => total.clamp(4, 20),
            }
        };
        Self {
            persona_aware: true,
            share_threshold_user: core.rag_share_threshold_user,
            share_threshold_char: core.rag_share_threshold_char,
            share_threshold_rama: core.rag_share_threshold_rama,
            max_memories,
            max_summary_chars: core.rag_max_summary_chars as usize,
            include_graph_entities: core.rag_include_graph_entities,
        }
    }
}

// =========================================================
// 过滤与上下文构建
// =========================================================

/// 对检索结果执行 Persona-Aware 过滤。
///
/// 过滤规则:
/// - 若 result.share 存在且 < min_share，则过滤掉
/// - 若 result.share 为 None（L1 文档），不按 share 过滤
/// - rama 类型 min_share=0.0，即全量通过
///
/// 返回过滤后的结果列表。
pub fn filter_by_persona<'a>(
    results: &'a [SearchResult],
    persona_kind: PersonaKind,
    config: &RagConfig,
) -> Vec<&'a SearchResult> {
    if !config.persona_aware {
        return results.iter().collect();
    }

    let min_share = persona_kind.min_share(
        config.share_threshold_rama,
        config.share_threshold_user,
        config.share_threshold_char,
    );

    results
        .iter()
        .filter(|r| {
            match r.share {
                Some(share) => share >= min_share,
                None => true, // L1 文档无 share 字段，全部通过
            }
        })
        .collect()
}

/// 渲染单条记忆单元正文（`memory_context` 中一条的文本，不含编号）。
///
/// 规则:
/// - 摘要中的换行替换为空格、回车去除，保证单元单行；
/// - 超过 `max_chars` 截断并追加省略号（省略号计入上限）；
/// - 层前缀 `(L1)` / `(L2)`，未知层为 `(?)`；末尾追加两位小数的融合分。
///
/// 参数:
/// - `layer`: 文档层标识（`"l1"` / `"l2"`）。
/// - `summary`: 记忆摘要原文。
/// - `score`: 融合分。
/// - `max_chars`: 摘要字符上限。
///
/// 返回:
/// - `"{层前缀} {摘要} [score={分}]"`。
pub fn format_memory_unit_text(layer: &str, summary: &str, score: f64, max_chars: usize) -> String {
    let prefix = match layer {
        "l1" => "(L1)",
        "l2" => "(L2)",
        _ => "(?)",
    };

    let mut summary = summary.replace('\n', " ").replace('\r', "");
    if summary.chars().count() > max_chars {
        summary = summary.chars().take(max_chars).collect::<String>();
        summary.push('…');
    }

    format!("{prefix} {summary} [score={score:.2}]")
}

// =========================================================
// L1 注入行（时段 + 摘要 + 实体槽位）
// =========================================================

/// L1 行在截断时给摘要保留的最小字符数。
const L1_MIN_SUMMARY_CHARS: usize = 12;

/// 实体段引导符（`。实体：`，4 字符）。
const ENTITY_LEAD: &str = "。实体：";

/// `context_json` 的实体分类对象。
///
/// 字段约定:
/// - `persons` / `works` / `numbers`: 专名、作品名与数字，按数组顺序渲染；
/// - 缺字段按空数组处理；任一元素非字符串时整体回退为空（不猜测类型）。
#[derive(Debug, Default, Deserialize)]
struct EntitySlots {
    #[serde(default)]
    persons: Vec<String>,
    #[serde(default)]
    works: Vec<String>,
    #[serde(default)]
    numbers: Vec<String>,
}

/// `context_json` 顶层容器：只读取 `entities`，其余字段（如 `chat_partners`）忽略。
#[derive(Debug, Default, Deserialize)]
struct ContextEntities {
    #[serde(default)]
    entities: Option<EntitySlots>,
}

impl EntitySlots {
    /// 三类实体依次拼接为 `A、B、42`（去空、去重、保持出现顺序）。
    fn render(&self) -> String {
        let mut rendered: Vec<String> = Vec::new();
        for item in self
            .persons
            .iter()
            .chain(self.works.iter())
            .chain(self.numbers.iter())
        {
            let item = single_line(item);
            if item.is_empty() || rendered.iter().any(|existing| existing == &item) {
                continue;
            }
            rendered.push(item);
        }
        rendered.join("、")
    }
}

/// 解析 `context_json` 中的实体槽位（非法 JSON / 缺字段 → 全空）。
fn parse_entity_slots(context_json: Option<&str>) -> EntitySlots {
    context_json
        .and_then(|json| serde_json::from_str::<ContextEntities>(json).ok())
        .and_then(|context| context.entities)
        .unwrap_or_default()
}

/// 归一为单行（换行替换为空格、回车去除）。
fn single_line(text: &str) -> String {
    text.replace('\n', " ").replace('\r', "").trim().to_string()
}

/// 渲染 L1 记忆单元正文（时段 + 摘要 + 氛围 + 实体槽位）。
///
/// 规则:
/// - 基础格式 `(L1) {摘要}`；有时段时为 `(L1) {时段} — {摘要}`；
/// - 依次追加 `。氛围：{氛围}`（有值）与 `。实体：{实体}`（有值）；
/// - 末尾追加两位小数的融合分 ` [score={分}]`；
/// - 总长不超过 `max_chars`：超限先丢氛围，仍超限再截摘要（保留时段、实体与分数），
///   实体本身挤压摘要空间时先截实体并加省略号；
/// - 摘要与氛围去换行，保证单元单行。
///
/// 参数:
/// - `time_period`: 时间段（清晨/上午/…；`None` 或空白不渲染）。
/// - `summary`: L1 摘要原文。
/// - `atmosphere`: 气氛描述（`None` 或空白不渲染）。
/// - `context_json`: L1 分组上下文 JSON（读取其中的 `entities`）。
/// - `score`: 融合分。
/// - `max_chars`: 单元总字符上限。
///
/// 返回:
/// - 单行单元正文；`max_chars = 0` 时为空串。
pub fn format_l1_memory_unit_text(
    time_period: Option<&str>,
    summary: &str,
    atmosphere: Option<&str>,
    context_json: Option<&str>,
    score: f64,
    max_chars: usize,
) -> String {
    format_l1_memory_unit_text_with_evidence(
        time_period,
        summary,
        atmosphere,
        context_json,
        &[],
        score,
        max_chars,
    )
}

/// 渲染 L1 记忆单元正文，并在独立段追加 1–2 条证据线索。
///
/// 规则:
/// - 摘要行沿用 [`format_l1_memory_unit_text`] 的全部裁剪口径（`max_chars` 只约束摘要行）；
/// - 证据段独立裁剪：最多 2 条、每条不超过 [`EVIDENCE_NOTE_MAX_CHARS`] 字，
///   以 `；证据：` 起段、条目之间以 `；` 分隔；
/// - 无证据或证据全为空 → 与现行格式逐字一致。
///
/// 参数:
/// - `time_period` / `summary` / `atmosphere` / `context_json` / `score` / `max_chars`:
///   同 [`format_l1_memory_unit_text`]；
/// - `evidence_notes`: L1 结构化证据线索。
pub fn format_l1_memory_unit_text_with_evidence(
    time_period: Option<&str>,
    summary: &str,
    atmosphere: Option<&str>,
    context_json: Option<&str>,
    evidence_notes: &[EvidenceNote],
    score: f64,
    max_chars: usize,
) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut text = format_l1_base_line(
        time_period,
        summary,
        atmosphere,
        context_json,
        score,
        max_chars,
    );
    append_evidence_notes(&mut text, evidence_notes);
    text
}

/// 证据条目单条字符上限。
const EVIDENCE_NOTE_MAX_CHARS: usize = 60;
/// 单条注入行追加的证据条数上限。
const EVIDENCE_MAX_NOTES: usize = 2;

/// 在摘要行末尾追加证据段（独立裁剪，不改变摘要行的裁剪结果）。
fn append_evidence_notes(text: &mut String, notes: &[EvidenceNote]) {
    let mut appended = 0usize;
    for note in notes {
        if appended >= EVIDENCE_MAX_NOTES {
            break;
        }
        let note_text = single_line(&note.text);
        if note_text.is_empty() {
            continue;
        }
        let note_text = ramaria_core::text::truncate_chars(&note_text, EVIDENCE_NOTE_MAX_CHARS);
        if appended == 0 {
            text.push_str("；证据：");
        } else {
            text.push('；');
        }
        text.push_str(&note_text);
        appended += 1;
    }
}

/// 渲染不含证据段的 L1 单元正文（时段 + 摘要 + 氛围 + 实体槽位）。
fn format_l1_base_line(
    time_period: Option<&str>,
    summary: &str,
    atmosphere: Option<&str>,
    context_json: Option<&str>,
    score: f64,
    max_chars: usize,
) -> String {
    if max_chars == 0 {
        return String::new();
    }

    let summary = single_line(summary);
    let atmosphere = atmosphere.map(single_line).filter(|text| !text.is_empty());
    let mut entities = parse_entity_slots(context_json).render();
    let prefix = match time_period.map(single_line).filter(|time| !time.is_empty()) {
        Some(time) => format!("(L1) {time} — "),
        None => "(L1) ".to_string(),
    };
    let suffix = format!(" [score={score:.2}]");

    // 1. 完整形态放得下 → 直接返回
    let full = assemble_l1_line(&prefix, &summary, atmosphere.as_deref(), &entities, &suffix);
    if full.chars().count() <= max_chars {
        return full;
    }

    // 2. 丢氛围后放得下 → 保留摘要与实体
    let without_atmosphere = assemble_l1_line(&prefix, &summary, None, &entities, &suffix);
    if without_atmosphere.chars().count() <= max_chars {
        return without_atmosphere;
    }

    // 3. 截摘要：保留时段、实体与分数
    let mut available =
        max_chars.saturating_sub(prefix.chars().count() + l1_tail_chars(&entities, &suffix));
    if available < L1_MIN_SUMMARY_CHARS && !entities.is_empty() {
        // 实体挤压摘要空间 → 先截实体，为摘要留出下限
        entities = shrink_entities(&entities, &prefix, &suffix, max_chars);
        available =
            max_chars.saturating_sub(prefix.chars().count() + l1_tail_chars(&entities, &suffix));
    }
    let summary = ramaria_core::text::truncate_chars(&summary, available);

    let text = assemble_l1_line(&prefix, &summary, None, &entities, &suffix);
    // 极端配置（上限小于固定部分）仍保证总长约束
    if text.chars().count() > max_chars {
        ramaria_core::text::truncate_chars(&text, max_chars)
    } else {
        text
    }
}

/// 摘要之后的固定尾段字符数（实体段 + 分数后缀）。
fn l1_tail_chars(entities: &str, suffix: &str) -> usize {
    let entity_chars = if entities.is_empty() {
        0
    } else {
        ENTITY_LEAD.chars().count() + entities.chars().count()
    };
    entity_chars + suffix.chars().count()
}

/// 截短实体段，使摘要至少保留 [`L1_MIN_SUMMARY_CHARS`] 字符。
fn shrink_entities(entities: &str, prefix: &str, suffix: &str, max_chars: usize) -> String {
    // 预算 = 总上限 − 前缀 − 分数 − 摘要下限（含省略号）− 实体引导符
    let budget = max_chars
        .saturating_sub(prefix.chars().count() + suffix.chars().count() + L1_MIN_SUMMARY_CHARS + 1)
        .saturating_sub(ENTITY_LEAD.chars().count());
    if budget <= 1 {
        return String::new();
    }
    format!(
        "{}…",
        ramaria_core::text::truncate_chars_bare(entities, budget - 1)
    )
}

/// 拼接 L1 行（各段已归一为单行）。
fn assemble_l1_line(
    prefix: &str,
    summary: &str,
    atmosphere: Option<&str>,
    entities: &str,
    suffix: &str,
) -> String {
    let mut text = String::with_capacity(prefix.len() + summary.len() + suffix.len() + 32);
    text.push_str(prefix);
    text.push_str(summary);
    if let Some(atmosphere) = atmosphere {
        text.push_str("。氛围：");
        text.push_str(atmosphere);
    }
    if !entities.is_empty() {
        text.push_str(ENTITY_LEAD);
        text.push_str(entities);
    }
    text.push_str(suffix);
    text
}

/// 将过滤后的检索结果格式化为上下文文本（供 System Prompt Block C 使用）。
///
/// 格式:
/// ```text
/// [相关记忆]
/// 1. (L1) 用户今天学习了Rust编程...
/// 2. (L2) 完成Rust项目 - 用户完成了第一个Rust项目...
/// 3. [图谱] Python - 关联: 机器学习, 数据清洗
/// ```
pub fn format_context_text(results: &[&SearchResult], config: &RagConfig) -> String {
    if results.is_empty() {
        return "[相关记忆]\n（无）".to_string();
    }

    let mut lines = Vec::with_capacity(results.len() + 2);
    lines.push("[相关记忆]".to_string());

    for (i, result) in results.iter().enumerate() {
        if i >= config.max_memories {
            break;
        }

        let line = format_memory_unit_text(
            &result.layer,
            &result.doc_summary,
            result.rrf_score,
            config.max_summary_chars,
        );
        lines.push(format!("{}. {}", i + 1, line));
    }

    lines.join("\n")
}

/// 按层配额截断过滤后的检索结果。
///
/// 规则:
/// - 保持输入顺序（调用方已按衰减后分数降序传入）；
/// - L1 最多 `l1_k` 条、L2 最多 `l2_k` 条；
/// - 图谱实体与未知层放行，最终由 `max_memories` 总 cap 约束；
/// - 超配额条目按顺序记入返回的丢弃清单（id + 丢弃时刻分数）。
///
/// 参数:
/// - `filtered`: Persona-Aware 过滤后的结果引用（分数降序）。
/// - `l1_k`: L1 允许的最大条数。
/// - `l2_k`: L2 允许的最大条数。
///
/// 返回:
/// - 保留结果与 `(文档 id, 分数)` 形式的超配额清单。
pub(crate) fn apply_layer_quotas(
    filtered: Vec<&SearchResult>,
    l1_k: usize,
    l2_k: usize,
) -> (Vec<&SearchResult>, Vec<(String, f64)>) {
    let mut kept = Vec::with_capacity(filtered.len());
    let mut dropped = Vec::new();
    let mut l1_used = 0usize;
    let mut l2_used = 0usize;

    for result in filtered {
        let within = match result.layer.as_str() {
            "l1" if l1_used >= l1_k => false,
            "l2" if l2_used >= l2_k => false,
            "l1" => {
                l1_used += 1;
                true
            }
            "l2" => {
                l2_used += 1;
                true
            }
            // 图谱实体无独立配额：放行后由总 cap 统一约束
            _ => true,
        };
        if within {
            kept.push(result);
        } else {
            dropped.push((result.doc_id.to_string(), result.rrf_score));
        }
    }

    (kept, dropped)
}

// =========================================================
// 单元测试
// =========================================================

#[cfg(test)]
mod tests;
