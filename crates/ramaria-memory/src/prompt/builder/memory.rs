//! crates/ramaria-memory/src/prompt/builder/memory.rs - 记忆层（脉络层）构建
//!
//! 设计特点:
//! - `build_memory_layer`: 返回（系统提示记忆段, `ChatRequest.memory_context`）两路结果
//! - 有结构化候选时按单位字符收益统一选择：L1/L2 进 `memory_context`，脉络/原文/桥接进系统提示
//! - 原文子段优先渲染 L1 区间片段（独立候选），无片段入选时回退 utt 话语块
//! - 无候选时走既有预算分配与渲染（逐字段与旧路径一致，含相关记忆子段与占位）
//! - 原文片段按相似度降序整块取舍（跳过放不下的块，不做块内截断）；桥接保最近
//! - `build_cross_session_narrative`: 近期 L1 摘要串联为话题脉络引导句（锚点按句读截断）
//! - 无 I/O 与 LLM 依赖，纯字符串拼接

use crate::prompt::layers::{LayerBudgetConfig, allocate_memory_layer_budget, take_tail};
use crate::prompt::memory_select::{MemoryUnit, MemoryUnitKind, select_memory_units};
use crate::retriever::UttHit;

use super::{
    BRIDGE_LEAD, MEMORY_SECTION_INTRO, NARRATIVE_PLACEHOLDER, PromptConfig, PromptContext,
    RAG_PLACEHOLDER, UTT_LEAD,
};

/// utt 块间分隔符（空行，2 字符）。
const UTT_BLOCK_SEPARATOR: &str = "\n\n";

// =========================================================
// Memory 块: 记忆上下文（最高优先级）
// =========================================================

/// 组装记忆层块的系统提示段（丢弃 `memory_context` 通道，供普通装配调用）。
pub(super) fn build_memory(context: &PromptContext, config: &PromptConfig) -> String {
    build_memory_layer(context, config).0
}

/// 组装记忆层：返回（系统提示的记忆段, `ChatRequest.memory_context`）。
///
/// 路径分流:
/// - `context.memory_units` 为空 → 既有路径：预算分配器按固定顺序裁剪，
///   RAG 摘要渲染在系统提示的 `## 相关历史记忆` 子段（返回值第二项恒为 None）。
/// - 非空 → 选择路径：L1/L2 与近期脉络统一贪心选择，召回类渲染为
///   `[相关记忆]` 文本单独注入，系统提示只承载脉络/原文/桥接。
///
/// 返回:
/// - 第一项为系统提示的记忆段（无可注入内容时为空串，由装配器跳过）；
/// - 第二项为 `ChatRequest.memory_context`（仅选择路径产生）。
pub(super) fn build_memory_layer(
    context: &PromptContext,
    config: &PromptConfig,
) -> (String, Option<String>) {
    if context.memory_units.is_empty() {
        return (build_memory_legacy(context, config), None);
    }
    build_memory_selected(context, config)
}

/// 既有路径：固定顺序裁剪 + 相关历史记忆子段（含占位）。
///
/// 接入脉络层预算分配器——预算取 `PromptConfig.memory_layer_budget_chars`
/// （服务层注入 `[retrieval]` 配置键，默认 1600）；`None` 时回退 `LayerBudgetConfig` 缺省。
/// 超限裁剪顺序：原文块 → 桥接头部 → 相关记忆 → 脉络保最近。
///
/// 子段落结构:
/// 1. `## 近期对话脉络` — 最近 1-3 条 L1 摘要的叙事引导句（预算内保最近）
/// 2. `## 相关历史记忆` — RAG 检索结果（条件注入）
/// 3. `## 原文片段` — utt 话语块（白名单外为 None 不产生段落）
/// 4. `## 桥接（上一会话尾部）` — 上一会话尾部原文
///
/// 探针消融（B0/B1/F4/S_*）:
/// - `config.include_narrative` / `include_memory_rag` / `include_utt` /
///   `include_bridge` 逐子段控制渲染；对应子段关闭时连同占位提示一起跳过。
/// - 全部子段关闭（B0 无记忆注入）→ 整个记忆块不产生（返回空串，由装配器跳过）。
fn build_memory_legacy(context: &PromptContext, config: &PromptConfig) -> String {
    // B0 无记忆注入：所有记忆子段关闭 → 整块不产生（含头部与占位）。
    if !config.include_narrative
        && !config.include_memory_rag
        && !config.include_utt
        && !config.include_bridge
    {
        return String::new();
    }

    let mut parts: Vec<String> = Vec::with_capacity(2);

    parts.push(MEMORY_SECTION_INTRO.to_string());

    // 脉络层预算分配：取 PromptConfig.memory_layer_budget_chars
    // （服务层注入配置键，默认 1600）；None 回退 LayerBudgetConfig 缺省。
    let budget = config
        .memory_layer_budget_chars
        .unwrap_or_else(|| LayerBudgetConfig::default().budget_chars());
    let alloc = allocate_memory_layer_budget(
        context.utt_context.as_deref(),
        context.bridge_context.as_deref(),
        &context.recent_session_summaries,
        context.memory_context.as_deref(),
        budget,
    );

    // 近期对话脉络（预算内保最近；预算不足时显示"无历史对话"）
    if config.include_narrative {
        if alloc.summaries.is_empty() {
            parts.push(format!("\n\n## 近期对话脉络\n{}", NARRATIVE_PLACEHOLDER));
        } else {
            let narrative = build_cross_session_narrative(&alloc.summaries);
            let mut lines = vec!["\n\n## 近期对话脉络".to_string(), narrative];

            // 逐条列出近期摘要（截断到 120 字符）
            for (i, summary) in alloc.summaries.iter().enumerate() {
                let display = ramaria_core::text::truncate_chars(summary, 120);
                lines.push(format!("  {}. {}", i + 1, display));
            }

            parts.push(lines.join("\n"));
        }
    }

    // 相关历史记忆（RAG 结果；预算内句子边界截断）
    if config.include_memory_rag {
        match &alloc.rag {
            Some(rag) if !rag.trim().is_empty() => {
                // 段落标题已表明内容性质；引用时机由记忆层首段引导统一约束
                parts.push(format!("\n\n## 相关历史记忆\n{rag}"));
            }
            _ => {
                parts.push(format!("\n\n## 相关历史记忆\n{RAG_PLACEHOLDER}"));
            }
        }
    }

    // 原文片段（utt 话语块；预算不足/白名单外为 None → 不产生段落）
    if config.include_utt {
        if let Some(utt) = alloc.utt.as_deref().filter(|utt| !utt.trim().is_empty()) {
            parts.push(format!("\n\n## 原文片段\n{UTT_LEAD}{utt}"));
        }
    }

    // 桥接（上一会话尾部；预算不足/开关关闭/白名单外为 None → 不产生段落）
    if config.include_bridge {
        if let Some(bridge) = alloc
            .bridge
            .as_deref()
            .filter(|bridge| !bridge.trim().is_empty())
        {
            parts.push(format!(
                "\n\n## 桥接（上一会话尾部）\n{}{}",
                BRIDGE_LEAD, bridge
            ));
        }
    }

    parts.join("")
}

/// 选择路径：候选统一贪心选择后按通道分流渲染。
///
/// 渲染规则:
/// - 召回类（L1/L2）按选择顺序渲染为 `[相关记忆]` + 编号行，作为 `memory_context` 返回，
///   不再进入系统提示（不产生 `## 相关历史记忆` 及其占位）；
/// - 近期脉络按 `created_at` 降序（展示顺序）渲染在 `## 近期对话脉络` 下，
///   候选存在但全部被预算挤掉时放占位；
/// - 原文子段：有 `L1Excerpt` 入选时按选择顺序渲染片段（不再注入 utt 块）；
///   无片段入选时 utt 块在剩余预算内整块取舍兜底（跳过放不下的块）；
/// - 桥接在剩余预算内整段取舍（保最近）；
/// - 完全无内容（含占位触发条件不成立）时整段返回空串。
fn build_memory_selected(
    context: &PromptContext,
    config: &PromptConfig,
) -> (String, Option<String>) {
    // 所有记忆子段关闭 → 整块不产生
    if !config.include_narrative
        && !config.include_memory_rag
        && !config.include_utt
        && !config.include_bridge
    {
        return (String::new(), None);
    }

    let budget = config
        .memory_layer_budget_chars
        .unwrap_or_else(|| LayerBudgetConfig::default().budget_chars());

    // 候选按子段开关过滤（召回与脉络互不影响；原文片段跟随原文通道开关）
    let candidates: Vec<MemoryUnit> = context
        .memory_units
        .iter()
        .filter(|unit| match unit.kind {
            MemoryUnitKind::L1Summary | MemoryUnitKind::L2Event => config.include_memory_rag,
            MemoryUnitKind::L1Excerpt | MemoryUnitKind::L2Excerpt => config.include_utt,
            MemoryUnitKind::RecentNarrative => config.include_narrative,
        })
        .cloned()
        .collect();
    let has_narrative_candidate = candidates
        .iter()
        .any(|unit| unit.kind == MemoryUnitKind::RecentNarrative);

    let selection = select_memory_units(&candidates, budget);

    // 归因指标：层内归一前后选中 L1 条数（前 = 候选池，后 = 实际入选）。
    tracing::debug!(
        l1_candidates = candidates
            .iter()
            .filter(|unit| unit.kind == MemoryUnitKind::L1Summary)
            .count(),
        l1_selected = selection
            .units
            .iter()
            .filter(|unit| unit.kind == MemoryUnitKind::L1Summary)
            .count(),
        "层内归一对 L1 入选条数的影响（前 = 候选，后 = 入选）"
    );

    let mut recall_lines: Vec<&str> = Vec::new();
    let mut excerpt_lines: Vec<&str> = Vec::new();
    let mut narrative_units: Vec<&MemoryUnit> = Vec::new();
    for unit in &selection.units {
        match unit.kind {
            MemoryUnitKind::L1Summary | MemoryUnitKind::L2Event => {
                recall_lines.push(unit.text.as_str())
            }
            MemoryUnitKind::L1Excerpt | MemoryUnitKind::L2Excerpt => {
                excerpt_lines.push(unit.text.as_str())
            }
            MemoryUnitKind::RecentNarrative => narrative_units.push(unit),
        }
    }

    let memory_context = if recall_lines.is_empty() {
        None
    } else {
        let mut text = String::from("[相关记忆]");
        for (index, line) in recall_lines.iter().enumerate() {
            text.push_str(&format!("\n{}. {}", index + 1, line));
        }
        Some(text)
    };

    // 展示顺序按时间降序（选择顺序是收益序，展示按时间读起来更连贯）
    narrative_units.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| left.id.cmp(&right.id))
    });

    let mut remaining = budget.saturating_sub(selection.used_chars);

    // 桥接：整段放得下则整段，否则按行保最近（截断提示计入剩余预算）
    let bridge = if config.include_bridge {
        context
            .bridge_context
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| {
                let chars = text.chars().count();
                if chars <= remaining {
                    remaining -= chars;
                    text.to_string()
                } else {
                    let tail = take_tail(text, remaining);
                    remaining = remaining.saturating_sub(tail.chars().count());
                    tail
                }
            })
            .filter(|text| !text.is_empty())
    } else {
        None
    };

    // 原文片段：有入选片段时片段独占原文子段（不再注入 utt 块）；
    // 无片段入选（含全部超预算）时按剩余预算用 utt 块兜底。
    let utt = if config.include_utt {
        if excerpt_lines.is_empty() {
            context
                .utt_context
                .as_deref()
                .map(|text| pick_utt_blocks(text, remaining))
                .filter(|text| !text.is_empty())
        } else {
            Some(excerpt_lines.join(UTT_BLOCK_SEPARATOR))
        }
    } else {
        None
    };

    let narrative_section = if narrative_units.is_empty() {
        None
    } else {
        let texts: Vec<String> = narrative_units
            .iter()
            .map(|unit| unit.text.clone())
            .collect();
        let mut lines = vec![
            "## 近期对话脉络".to_string(),
            build_cross_session_narrative(&texts),
        ];
        for (index, unit) in narrative_units.iter().enumerate() {
            lines.push(format!("  {}. {}", index + 1, unit.text));
        }
        Some(lines.join("\n"))
    };

    // 只有真实内容（含单独的 memory_context）才产生记忆段；占位本身不算内容
    let has_content = memory_context.is_some()
        || narrative_section.is_some()
        || utt.is_some()
        || bridge.is_some();
    if !has_content {
        return (String::new(), memory_context);
    }

    let mut parts: Vec<String> = Vec::with_capacity(4);
    parts.push(MEMORY_SECTION_INTRO.to_string());

    if config.include_narrative {
        match narrative_section {
            Some(section) => parts.push(format!("\n\n{section}")),
            None if has_narrative_candidate => {
                parts.push(format!("\n\n## 近期对话脉络\n{NARRATIVE_PLACEHOLDER}"));
            }
            None => {}
        }
    }
    if let Some(utt) = &utt {
        parts.push(format!("\n\n## 原文片段\n{UTT_LEAD}{utt}"));
    }
    if let Some(bridge) = &bridge {
        parts.push(format!(
            "\n\n## 桥接（上一会话尾部）\n{BRIDGE_LEAD}{bridge}"
        ));
    }

    (parts.join(""), memory_context)
}

/// 在预算内整块挑选原文片段（块按相似度降序传入）。
///
/// 规则:
/// - 以空行切块，块间分隔符（2 字符）计入预算；
/// - 放不下的块直接跳过并继续看后续块（不截半、不因单块过大提前结束）；
/// - 空块跳过。
fn pick_utt_blocks(text: &str, budget: usize) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut used = 0usize;

    for block in text.split(UTT_BLOCK_SEPARATOR) {
        let block = block.trim();
        if block.is_empty() {
            continue;
        }
        let chars = block.chars().count();
        let separator = if kept.is_empty() { 0 } else { 2 };
        if used + separator + chars > budget {
            continue;
        }
        used += separator + chars;
        kept.push(block);
    }

    kept.join(UTT_BLOCK_SEPARATOR)
}

// =========================================================
// utt 原文片段渲染与预算裁剪
// =========================================================

/// 按预算渲染【原文片段】段落内容（整块保留/丢弃，超预算按相似度从低到高丢整块）。
///
/// 规则:
/// - `hits` 必须按得分降序传入（检索侧保证）。
/// - 从高分到低分整块累加：未超预算的块全部保留，首个超预算的块及其后全部丢弃
///   （不做块内截断——原文是整体引用的，截断会破坏语义）。
///
/// 参数:
/// - `hits`: 检索命中（按得分降序）。
/// - `max_block_chars`: 全部块合计的字符预算上限（`[utt].max_block_chars`）。
///
/// 返回:
/// - 块文本序列（块间空行分隔）；`hits` 为空或首块即超预算时返回空字符串。
pub fn render_utt_context(hits: &[UttHit], max_block_chars: usize) -> String {
    let mut kept: Vec<String> = Vec::new();
    let mut used = 0usize;

    for hit in hits {
        let text = hit.doc.block_text.trim();
        if text.is_empty() {
            continue;
        }
        let chars = text.chars().count();
        if used + chars > max_block_chars {
            // 超预算：丢整块（含其后所有块——已按相似度降序，剩余相似度更低）
            break;
        }
        kept.push(text.to_string());
        used += chars;
    }

    kept.join("\n\n")
}

/// 按固定长度切块渲染【原文片段】段落内容（flat-rag 对照口径）。
///
/// 职责:
/// - 把每个命中块的文本切成等长片段，再按命中顺序（即相关性降序）装入预算；
///   与 [`render_utt_context`] 的整块语义并列，供评测的平铺片段对照使用。
///
/// 规则:
/// - `chunk_chars == 0` 返回空串；
/// - `hits` 必须按得分降序传入（检索侧保证）；空块跳过；
/// - 每块 `trim` 后按 Unicode 字符边界切成长度不超过 `chunk_chars` 的连续片段，
///   最后一段可短于 `chunk_chars`；
/// - 片段之间以空行（2 字符）分隔，分隔符计入预算；
/// - 整段放得下就整段装入；放不下时若扣除分隔符仍有剩余空间，装入该片段前缀
///   作为最后一段并立即结束；剩余空间连分隔符都放不下时直接结束；
/// - 不做段内省略号。
///
/// 说明:
/// - 固定长度是片段上限，预算尾部允许短前缀，保证预算被填满；
/// - 定长 chunk 只求对照口径一致，不追求句读完整；产品路径用
///   [`render_utt_context`] 的整块语义，保持原文引用完整。
///
/// 参数:
/// - `hits`: 检索命中（按得分降序）。
/// - `chunk_chars`: 单个片段的字符上限（0 表示不注入）。
/// - `max_block_chars`: 全部片段合计的字符预算上限（分隔符计入）。
///
/// 返回:
/// - 片段序列（空行分隔）；无可用片段时返回空字符串。
pub fn render_utt_chunks(hits: &[UttHit], chunk_chars: usize, max_block_chars: usize) -> String {
    if chunk_chars == 0 {
        return String::new();
    }

    const SEPARATOR_CHARS: usize = 2;
    let mut kept: Vec<String> = Vec::new();
    let mut used = 0usize;

    for hit in hits {
        let text = hit.doc.block_text.trim();
        if text.is_empty() {
            continue;
        }

        // 先收集每个片段的起始字节位（按字符计数，避免在多字节字符中间截断）。
        let mut offsets = vec![0usize];
        for (index, (offset, _)) in text.char_indices().enumerate() {
            if index > 0 && index % chunk_chars == 0 {
                offsets.push(offset);
            }
        }
        offsets.push(text.len());

        for pair in offsets.windows(2) {
            let chunk = &text[pair[0]..pair[1]];
            let chars = chunk.chars().count();
            let separator = if kept.is_empty() { 0 } else { SEPARATOR_CHARS };
            if used + separator + chars <= max_block_chars {
                kept.push(chunk.to_string());
                used += separator + chars;
                continue;
            }

            // 整段放不下：剩余空间扣除分隔符后仍有位置时，装入前缀填满预算。
            let remaining = max_block_chars - used;
            if remaining > separator {
                kept.push(ramaria_core::text::truncate_chars_bare(
                    chunk,
                    remaining - separator,
                ));
            }
            return kept.join("\n\n");
        }
    }

    kept.join("\n\n")
}

/// 从近期 L1 摘要构建跨 session 叙事引导句。
///
/// 职责:
/// - 将孤立的 L1 摘要串联为话题脉络，告知 LLM 与对方聊过哪些话题。
/// - 多条摘要时追加用途指令，供 LLM 判断是否顺势延续话题。
///
/// 算法:
/// - 取最近 3 条摘要，按句读截取不超过 30 字符的话题锚点。
/// - 反转为主题时间线（最早→最近）后以"、"串联。
/// - 单条输出"你和对方聊过：{话题}。"；多条追加"可据此继续话题"。
///
/// 参数:
/// - `summaries`: 按时间降序排列的 L1 摘要文本列表。
///
/// 返回:
/// - 叙事引导句字符串。
pub fn build_cross_session_narrative(summaries: &[String]) -> String {
    if summaries.is_empty() {
        return String::new();
    }

    // 取最近 3 条
    let recent: Vec<&String> = summaries.iter().take(3).collect();

    // 提取每条摘要的话题锚点：优先在句读处收束，避免多话题混成一句
    let topics: Vec<String> = recent
        .iter()
        .map(|s| truncate_topic_anchor(s, TOPIC_ANCHOR_MAX_CHARS))
        .collect();

    // 反转为主题时间线（最早→最近）
    let mut timeline = topics.clone();
    timeline.reverse();

    let count = timeline.len();
    let topic_list = timeline.join("、");

    // 生成引导句：话题事实 + 多条时的延续用途
    if count == 1 {
        format!("你和对方聊过：{topic_list}。")
    } else {
        format!("你和对方聊过：{topic_list}。可据此继续话题。")
    }
}

// =========================================================
// 话题锚点截断
// =========================================================

/// 话题锚点字符上限。
const TOPIC_ANCHOR_MAX_CHARS: usize = 30;

/// 句末标点：优先作为锚点的收束位置。
fn is_sentence_end(c: char) -> bool {
    matches!(c, '。' | '！' | '？' | '!' | '?')
}

/// 次级句读：无句末标点时用于收束，避免把半句带进锚点。
fn is_clause_break(c: char) -> bool {
    matches!(c, '；' | ';' | '，' | ',' | '、')
}

/// 清理锚点首尾空白与末尾句读，便于多条锚点以"、"串联。
fn strip_anchor_tail(text: &str) -> String {
    text.trim()
        .trim_end_matches(|c: char| is_sentence_end(c) || is_clause_break(c))
        .trim()
        .to_string()
}

/// 按句读截取话题锚点。
///
/// 规则:
/// - 字符数不超过 `max_chars` → 保留全文，仅清理末尾句读。
/// - 超长 → 在窗口内截到最后一个句末标点之后。
/// - 无可用句末标点 → 截到最后一个次级句读之前。
/// - 无任何句读 → 按 `max_chars` 硬切。
///
/// 参数:
/// - `text`: 原始摘要文本。
/// - `max_chars`: 锚点字符上限。
///
/// 返回:
/// - 清理末尾标点后的锚点；清理后为空时回退为硬切文本。
fn truncate_topic_anchor(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let chars: Vec<char> = trimmed.chars().collect();
    let hard_cut: String = chars.iter().take(max_chars).collect();

    let body = if chars.len() <= max_chars {
        trimmed.to_string()
    } else {
        let window = &chars[..max_chars];
        window
            .iter()
            .rposition(|c| is_sentence_end(*c))
            .filter(|index| *index > 0)
            .map(|index| &window[..=index])
            .or_else(|| {
                window
                    .iter()
                    .rposition(|c| is_clause_break(*c))
                    .filter(|index| *index > 0)
                    .map(|index| &window[..index])
            })
            .map(|slice| slice.iter().collect())
            .unwrap_or_else(|| hard_cut.clone())
    };

    let cleaned = strip_anchor_tail(&body);
    if cleaned.is_empty() {
        hard_cut
    } else {
        cleaned
    }
}
