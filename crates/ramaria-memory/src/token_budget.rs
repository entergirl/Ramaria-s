//! crates/ramaria-memory/src/token_budget.rs - Token 预算管理模块
//!
//! 设计特点:
//! - 字符数估算 token 数: 中文 ≈ len/2，英文 ≈ len/4
//! - 预算分配优先级: System Prompt → RAG 上下文 → 对话历史（新→旧）
//! - 统一注入池：行为层为固定块始终保留，其余通道与 RAG 按配置顺序整块取舍
//! - 句子边界截断（。！？\n），不硬切单词或中文字符
//! - 不引入 tiktoken-rs，保持零外部 tokenizer 依赖
//! - 纯函数设计，可独立单元测试，零 I/O

use ramaria_core::config::{InjectionBudgetConfig, InjectionSlot};
use ramaria_core::traits::ChatMessage;

// =========================================================
// Token 估算
// =========================================================

/// 基于字符数估算 token 数量。
///
/// 策略:
/// - 中文/CJK 字符（Unicode 范围 U+4E00..U+9FFF, U+3000..U+303F 等）: n/2
/// - 英文/拉丁字符（含空格、标点）: n/4
/// - 其他字符: n/2（保守估算）
///
/// 参数:
/// - `text`: 待估算的文本。
///
/// 返回:
/// - 估算的 token 数（最小为 1）。
///
/// 说明:
/// - 这是粗略估算，精确值需 tiktoken 或类似 tokenizer。
/// - 对中文的 2 chars/token、英文的 4 chars/token 是常见经验值。
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }

    let (cjk_count, latin_count, other_count) = count_char_types(text);
    // 中文 ≈ 2 chars/token，英文 ≈ 4 chars/token，其他 ≈ 2 chars/token（保守）
    let cjk_tokens = (cjk_count as f64 / 2.0).ceil() as usize;
    let latin_tokens = (latin_count as f64 / 4.0).ceil() as usize;
    let other_tokens = (other_count as f64 / 2.0).ceil() as usize;

    (cjk_tokens + latin_tokens + other_tokens).max(1)
}

/// 统计文本中各类字符的数量。
fn count_char_types(text: &str) -> (usize, usize, usize) {
    let mut cjk = 0usize;
    let mut latin = 0usize;
    let mut other = 0usize;

    for ch in text.chars() {
        if is_cjk(ch) {
            cjk += 1;
        } else if ch.is_ascii_alphabetic() || ch.is_ascii_digit() || ch == ' ' {
            // 英文/数字/空格 → 按拉丁字符处理
            latin += 1;
        } else if ch.is_ascii_punctuation() {
            latin += 1; // 英文标点按拉丁字符
        } else {
            other += 1;
        }
    }

    (cjk, latin, other)
}

/// 判断字符是否为 CJK 统一表意文字（仅汉字，不含标点）。
///
/// 说明:
/// - 仅包含汉字 Unicode 区间，不包含 CJK 标点（、。）和全角形式（！＂）。
/// - 标点和全角字符按 `other` 类别处理（保守估算 n/2）。
fn is_cjk(ch: char) -> bool {
    matches!(
        ch,
        '\u{4E00}'..='\u{9FFF}'     // CJK Unified Ideographs
        | '\u{3400}'..='\u{4DBF}'   // CJK Extension A
        | '\u{20000}'..='\u{2A6DF}' // CJK Extension B
        | '\u{F900}'..='\u{FAFF}'   // CJK Compatibility Ideographs
    )
}

// =========================================================
// 句子边界截断（委托统一字符边界工具）
// =========================================================

/// 在句子边界截断文本。
///
/// 策略（语义由 `ramaria_core::text::truncate_chars_at_sentence_boundary` 统一实现）:
/// - 在 `max_chars` 限制内寻找最近的句子终止符（`。！？\n`）。
/// - 若找不到句子边界，在最后空白处截断。
/// - 若无空白，直接按 `max_chars` 硬截断。
/// - 截断后添加省略号 `…` 作为视觉提示。
///
/// 参数:
/// - `text`: 待截断的文本。
/// - `max_chars`: 最大字符数限制。
///
/// 返回:
/// - 截断后的文本（含 `…` 后缀）。
pub fn truncate_at_boundary(text: &str, max_chars: usize) -> String {
    ramaria_core::text::truncate_chars_at_sentence_boundary(text, max_chars)
}

// =========================================================
// Token 预算分配配置
// =========================================================

/// Token 预算配置。
///
/// 字段约定:
/// - `system_prompt_reserve`: System Prompt 预留 token 数，默认 1000。
/// - `output_reserve`: 输出预留 token 数（对齐 `max_tokens` 参数）。
/// - `context_window`: 模型上下文窗口 token 总数。
#[derive(Debug, Clone)]
pub struct TokenBudgetConfig {
    /// System Prompt 预留（默认 1000）
    pub system_prompt_reserve: usize,
    /// 上下文窗口总大小
    pub context_window: usize,
    /// LLM 最大输出 tokens（对齐 provider 配置）
    pub max_output_tokens: u32,
}

impl TokenBudgetConfig {
    /// 创建新的 TokenBudgetConfig。
    pub fn new(context_window: usize, max_output_tokens: u32) -> Self {
        Self {
            system_prompt_reserve: 1000,
            context_window,
            max_output_tokens,
        }
    }
}

// =========================================================
// 预算分配主函数
// =========================================================

/// 预算裁剪单元类型。
///
/// 职责:
/// - 标出被裁掉的是哪一处内容（三处可裁剪内容各一个取值），供调用方归类诊断。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetDropKind {
    /// System Prompt 被截断
    SystemPrompt,
    /// 记忆上下文被整段丢弃或截断
    MemoryContext,
    /// 对话历史消息被丢弃
    History,
}

/// 被预算裁掉的单元。
///
/// 字段约定:
/// - `kind`: 单元类型；
/// - `id`: 单元标识——system_prompt 固定 `system_prompt`、记忆上下文固定 `rag`、
///   历史消息为入参数组下标；
/// - `chars`: 被裁掉的字符数（历史消息为整条字符数）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetDrop {
    pub kind: BudgetDropKind,
    pub id: String,
    pub chars: usize,
}

/// token 预算分配结果。
///
/// 职责:
/// - 存放应用预算限制后的 system_prompt、memory_context 和 history。
#[derive(Debug, Clone)]
pub struct BudgetedContext {
    /// 可能被截断的 system prompt
    pub system_prompt: String,
    /// 可能被截断的记忆上下文
    pub memory_context: Option<String>,
    /// 被截断的对话历史（保留最近的消息）
    pub history: Vec<ChatMessage>,
    /// 估算的总 token 使用量
    pub estimated_tokens: usize,
    /// 因预算被裁掉的单元，按 system_prompt → memory_context → history 的处理顺序；
    /// history 按入参数组下标升序。未触发裁剪时为空。
    pub dropped: Vec<BudgetDrop>,
}

/// 应用 token 预算到对话上下文。
///
/// 优先级:
/// 1. System Prompt: 最大 `system_prompt_reserve` tokens（超长截断）
/// 2. RAG 记忆上下文: 按剩余预算填充，句子边界截断
/// 3. 对话历史: 从最新到最旧填充，每条消息独立截断
/// 4. 当前用户消息: 始终完整保留（不截断）
///
/// 参数:
/// - `system_prompt`: 原始 System Prompt。
/// - `memory_context`: 原始记忆上下文（已按 RRF score 排序）。
/// - `history`: 对话历史（按时间升序）。
/// - `user_message`: 当前用户消息。
/// - `config`: 预算配置。
///
/// 返回:
/// - `BudgetedContext`，包含预算分配后的各组件。
pub fn apply_token_budget(
    system_prompt: &str,
    memory_context: Option<&str>,
    history: &[ChatMessage],
    user_message: &str,
    config: &TokenBudgetConfig,
) -> BudgetedContext {
    let total_budget = config.context_window;

    // Step 1: 用户消息 token（始终保留完整）
    let user_tokens = estimate_tokens(user_message);

    // Step 2: 输出预留
    let output_reserve = config.max_output_tokens as usize;

    // 裁剪清单：按 system_prompt → memory_context → history 的顺序登记
    let mut dropped: Vec<BudgetDrop> = Vec::new();

    // Step 3: System Prompt（限制在 system_prompt_reserve 内）
    let (system_prompt_trimmed, system_tokens) =
        trim_system_prompt(system_prompt, config.system_prompt_reserve);
    let system_dropped_chars = system_prompt
        .chars()
        .count()
        .saturating_sub(system_prompt_trimmed.chars().count());
    if system_dropped_chars > 0 {
        dropped.push(BudgetDrop {
            kind: BudgetDropKind::SystemPrompt,
            id: "system_prompt".to_string(),
            chars: system_dropped_chars,
        });
    }

    // Step 4: 计算剩余预算（给记忆和历史的）
    let used_by_fixed = system_tokens + user_tokens + output_reserve;
    let flexible_budget = total_budget.saturating_sub(used_by_fixed);

    // Step 5: 分配记忆上下文（优先）
    let memory_source_chars = memory_context.map(|text| text.chars().count()).unwrap_or(0);
    let (memory_trimmed, memory_tokens) = trim_memory_context(memory_context, flexible_budget);
    let memory_kept_chars = memory_trimmed
        .as_deref()
        .map(|text| text.chars().count())
        .unwrap_or(0);
    if memory_source_chars > 0 && memory_kept_chars < memory_source_chars {
        dropped.push(BudgetDrop {
            kind: BudgetDropKind::MemoryContext,
            id: "rag".to_string(),
            chars: memory_source_chars - memory_kept_chars,
        });
    }

    // Step 6: 分配对话历史（剩余预算给历史）
    let history_budget = flexible_budget.saturating_sub(memory_tokens);
    let (history_trimmed, history_dropped) = trim_history(history, history_budget);
    for index in history_dropped {
        if let Some(msg) = history.get(index) {
            dropped.push(BudgetDrop {
                kind: BudgetDropKind::History,
                id: index.to_string(),
                chars: msg.content.chars().count(),
            });
        }
    }

    let estimated_tokens =
        used_by_fixed + memory_tokens + estimate_history_tokens(&history_trimmed);

    BudgetedContext {
        system_prompt: system_prompt_trimmed,
        memory_context: memory_trimmed,
        history: history_trimmed,
        estimated_tokens,
        dropped,
    }
}

// =========================================================
// 内部裁剪函数
// =========================================================

/// 裁剪 System Prompt 到预算内。
fn trim_system_prompt(system_prompt: &str, max_tokens: usize) -> (String, usize) {
    let tokens = estimate_tokens(system_prompt);
    if tokens <= max_tokens {
        return (system_prompt.to_string(), tokens);
    }
    // 粗略映射：tokens → chars（中文为主 ≈ 2x）
    let max_chars = max_tokens * 2;
    let trimmed = truncate_at_boundary(system_prompt, max_chars);
    let trimmed_tokens = estimate_tokens(&trimmed);
    (trimmed, trimmed_tokens)
}

/// 裁剪记忆上下文到预算内。
///
/// 上下文已按 RRF score 排序（由 RAG 系统保证），直接按字符截断即可。
fn trim_memory_context(memory_context: Option<&str>, max_tokens: usize) -> (Option<String>, usize) {
    let text = match memory_context {
        Some(t) if !t.is_empty() => t,
        _ => return (None, 0),
    };
    // 预算为 0 时直接返回 None（不留任何记忆上下文）
    if max_tokens == 0 {
        return (None, 0);
    }
    let tokens = estimate_tokens(text);
    if tokens <= max_tokens {
        return (Some(text.to_string()), tokens);
    }
    // 粗略映射，保留 char 比例
    let max_chars = (text.chars().count() as f64 * max_tokens as f64 / tokens as f64) as usize;
    let trimmed = truncate_at_boundary(text, max_chars.max(1));
    let trimmed_tokens = estimate_tokens(&trimmed);
    (Some(trimmed), trimmed_tokens)
}

/// 裁剪对话历史到预算内（从最新到最旧保留）。
///
/// 参数:
/// - `history`: 对话历史（按时间升序）；
/// - `max_tokens`: 历史可用 token 预算。
///
/// 返回:
/// - 保留的消息（按原顺序）与未保留消息在入参数组中的下标（升序）。
///
/// 说明:
/// - 自最新向最旧累计，遇到首条放不下的消息即停止（不做块内部分保留），
///   该条及其更旧的全部计入未保留。
fn trim_history(history: &[ChatMessage], max_tokens: usize) -> (Vec<ChatMessage>, Vec<usize>) {
    if history.is_empty() {
        return (Vec::new(), Vec::new());
    }
    if max_tokens == 0 {
        return (Vec::new(), (0..history.len()).collect());
    }

    let mut remaining = max_tokens;
    let mut kept: Vec<(usize, &ChatMessage)> = Vec::new();

    // 从最新到最旧遍历
    for (index, msg) in history.iter().enumerate().rev() {
        let msg_tokens = estimate_tokens(&msg.content);
        if msg_tokens <= remaining {
            kept.push((index, msg));
            remaining = remaining.saturating_sub(msg_tokens);
        } else {
            break;
        }
    }

    // 未保留 = 保留区间之前的全部下标（kept 按从新到旧收集，最旧一条的下标即分界）
    let kept_from = kept.last().map_or(history.len(), |(index, _)| *index);
    let dropped: Vec<usize> = (0..kept_from).collect();

    // 恢复为从旧到新排列
    kept.reverse();
    let kept = kept.into_iter().map(|(_, msg)| msg.clone()).collect();
    (kept, dropped)
}

/// 估算历史消息列表的总 token 数。
fn estimate_history_tokens(history: &[ChatMessage]) -> usize {
    history.iter().map(|m| estimate_tokens(&m.content)).sum()
}

// =========================================================
// 注入协调预算（RAG 基座 + 四层注入的协调分配）
// =========================================================

/// 协调预算分配结果。
///
/// 职责:
/// - 报告最终保留的注入块、RAG 记忆上下文、被整块丢弃的通道与统计，
///   供上层（prompt 装配 / app 编排）重建 system_prompt 与 `memory_context`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoordinatedInjection {
    /// 保留的注入块（每 slot 至多一项；顺序不保证与输入一致，
    /// 调用方按 slot 在原段落顺序上重建 system_prompt）。
    pub kept: Vec<(InjectionSlot, String)>,
    /// 协调后的 RAG 记忆上下文（`None` = 未注入 / 被整块丢弃）。
    pub memory_context: Option<String>,
    /// 被整块丢弃的注入通道（低优先先被裁；RAG 被整体丢弃时含 `Rag`）。
    pub dropped: Vec<InjectionSlot>,
    /// 池内保留 token（不含固定行为块；≤ `max_injection_tokens`）。
    pub pool_tokens: usize,
    /// 最终注入总 token（固定行为块 + 池内保留 + RAG）。
    pub injected_tokens: usize,
    /// 是否对最高优先内容触发过兜底句子截断（单块本身超出总池）。
    pub fallback_truncated: bool,
}

/// 在 RAG 基座与可裁注入块之间执行协调预算分配。
///
/// 语义:
/// - 预算池 = `config.max_injection_tokens`；参与池的通道 = `layers` 中除行为层
///   之外的可裁注入块（已按各自通道内预算渲染）+ `rag`（RAG 摘要文本）。
/// - 行为层是固定块：始终完整保留、不计入池预算、永不进入 `dropped`
///   （400 字符保底不参与裁剪）。
/// - 超预算时按 `config.order` 保留高优先通道：**低优先通道整块丢弃**（不做
///   块内截断，避免破坏语义），直到池内合计 ≤ 预算；若最高优先通道单块本身
///   超出总池，则对其做句子边界截断兜底（`fallback_truncated=true`）。
/// - `config.max_rag_tokens > 0` 时先对 RAG 摘要做独立上限截断，再入总池。
/// - `config.enabled=false` 时不做任何裁剪（原样保留——协调路径未启用的
///   防御，正常由调用方直接走既有路径）。
///
/// 边界处理:
/// - 预算为 0 / 极小：行为块仍保留，可裁通道全部丢弃，RAG 清空，
///   不 panic、不产生空占位。
/// - 各层内容为空（trim 后）或 RAG 为空白：自动跳过，不占预算。
/// - UTF-8 多字节边界：所有截断经 `ramaria_core::text` 统一字符边界工具，
///   不做字节硬切；估算采用 token→char 的保守映射（中文为主 ≈ 2 char/token，
///   裁剪后估算 token 恒 ≤ 预算）。
///
/// 参数:
/// - `layers`: 各注入通道的已渲染文本（可含空白项，调用方保证通道顺序）。
/// - `rag`: RAG 摘要文本（`None` / 空白 = 无 RAG 注入）。
/// - `config`: 注入协调预算配置（core `[injection_budget]`）。
///
/// 返回:
/// - `CoordinatedInjection`：保留项 / RAG / 丢弃统计 / 池内与总注入 token。
pub fn allocate_injection_budget(
    layers: &[(InjectionSlot, String)],
    rag: Option<&str>,
    config: &InjectionBudgetConfig,
) -> CoordinatedInjection {
    // 预处理：跳过空白注入块与空白 RAG
    let kept_layers: Vec<(InjectionSlot, String)> = layers
        .iter()
        .filter(|(_, content)| !content.trim().is_empty())
        .cloned()
        .collect();
    let rag_trimmed = rag.map(str::trim).filter(|s| !s.is_empty());

    // 行为层是固定块：与可裁通道分开，始终保留且不计入池
    let (fixed_layers, pool_layers): (Vec<_>, Vec<_>) = kept_layers
        .iter()
        .cloned()
        .partition(|(slot, _)| *slot == InjectionSlot::Behavior);
    let fixed_tokens: usize = fixed_layers
        .iter()
        .map(|(_, content)| estimate_tokens(content))
        .sum();

    let mut dropped: Vec<InjectionSlot> = Vec::new();
    let mut fallback_truncated = false;

    // 机制关闭 → 原样保留（防御；正常调用方不进入本函数）
    if !config.enabled {
        let rag_tokens = rag_trimmed.map_or(0, estimate_tokens);
        let pool_tokens = pool_layers
            .iter()
            .map(|(_, content)| estimate_tokens(content))
            .sum::<usize>()
            + rag_tokens;
        return CoordinatedInjection {
            memory_context: rag_trimmed.map(|s| s.to_string()),
            kept: kept_layers,
            dropped,
            pool_tokens,
            injected_tokens: fixed_tokens + pool_tokens,
            fallback_truncated,
        };
    }

    let budget = config.max_injection_tokens;
    if budget == 0 {
        // 预算 0：行为块保留，可裁通道全部丢弃，RAG 清空（固定骨架由上层保留）
        return CoordinatedInjection {
            kept: fixed_layers,
            memory_context: None,
            dropped: pool_layers.iter().map(|(slot, _)| *slot).collect(),
            pool_tokens: 0,
            injected_tokens: fixed_tokens,
            fallback_truncated: false,
        };
    }

    // ① RAG 独立上限（max_rag_tokens > 0 时生效，之后参与总池）
    let mut rag_owned = rag_trimmed.map(|s| s.to_string());
    if let Some(cap) = nonzero(config.max_rag_tokens) {
        // 先判断是否超限（借用结束），再 take 可变赋值，避免借用冲突
        let over_cap = rag_owned
            .as_deref()
            .is_some_and(|text| estimate_tokens(text) > cap);
        if over_cap {
            rag_owned = rag_owned.take().map(|text| trim_text_to_tokens(&text, cap));
            fallback_truncated = true;
        }
    }

    // ② 汇总可协调项（可裁注入块 + RAG），按保留顺序（高优先在前）稳定排序
    let mut items: Vec<(InjectionSlot, String, usize)> = pool_layers
        .iter()
        .map(|(slot, content)| (*slot, content.clone(), estimate_tokens(content)))
        .collect();
    if let Some(rag_text) = rag_owned.as_deref() {
        let tokens = estimate_tokens(rag_text);
        if tokens > 0 {
            items.push((InjectionSlot::Rag, rag_text.to_string(), tokens));
        }
    }
    // rank 越小越优先；未列入 order 的通道 rank = usize::MAX（最先被丢）
    items.sort_by_key(|(slot, _, _)| {
        config
            .order
            .iter()
            .position(|s| s == slot)
            .unwrap_or(usize::MAX)
    });

    // ③ 贪心保留：从高优先到低优先依次装入，首个放不下及其后全部丢弃
    let mut remaining = budget;
    let mut kept_pool: Vec<(InjectionSlot, String)> = Vec::new();
    let mut idx = 0usize;
    while idx < items.len() {
        let (slot, content, tokens) = &items[idx];
        if *tokens <= remaining {
            kept_pool.push((*slot, content.clone()));
            remaining -= *tokens;
            idx += 1;
        } else if kept_pool.is_empty() {
            // 最高优先项单块超池：句子边界截断兜底（保证池内不超预算）
            let trimmed = trim_text_to_tokens(content, budget);
            fallback_truncated = true;
            if !trimmed.is_empty() {
                kept_pool.push((*slot, trimmed));
            } else {
                dropped.push(*slot);
            }
            idx += 1;
            // 其后所有更低优先项丢弃
            for (s, _, _) in &items[idx..] {
                dropped.push(*s);
            }
            break;
        } else {
            // 该项放不下 → 该项及其后（更低优先）全部丢弃
            for (s, _, _) in &items[idx..] {
                dropped.push(*s);
            }
            break;
        }
    }

    // ④ 拆分 RAG 与注入块结果
    let mut kept_pool_layers: Vec<(InjectionSlot, String)> = Vec::new();
    let mut memory_context_out: Option<String> = None;
    for (slot, content) in kept_pool {
        if slot == InjectionSlot::Rag {
            memory_context_out = Some(content);
        } else {
            kept_pool_layers.push((slot, content));
        }
    }

    let pool_tokens = kept_pool_layers
        .iter()
        .map(|(_, c)| estimate_tokens(c))
        .sum::<usize>()
        + memory_context_out.as_deref().map_or(0, estimate_tokens);

    // 保留项 = 固定行为块（输入顺序）+ 池内保留（优先级顺序）
    let mut kept = fixed_layers;
    kept.extend(kept_pool_layers);

    CoordinatedInjection {
        kept,
        memory_context: memory_context_out,
        dropped,
        pool_tokens,
        injected_tokens: fixed_tokens + pool_tokens,
        fallback_truncated,
    }
}

/// 将正整数选项转为可判定的值（避免在表达式内重复写 0 判断）。
fn nonzero(v: usize) -> Option<usize> {
    if v > 0 { Some(v) } else { None }
}

/// 将文本裁剪到至多 `max_tokens`（估算口径，中文为主 ≈ 2 字符/token）。
///
/// 规则:
/// - 估算已在预算内 → 原样返回。
/// - 超限 → 先按 `max_tokens × 2` 字符（token→char 保守映射）做句子边界截断，
///   再按估算逐字符收紧（字符安全，`String::pop` 按 Unicode 字符边界移除），
///   直至估算 token ≤ `max_tokens`——防止"奇数个汉字 + 全角标点"等组合因
///   每类独立向上取整而突破预算；预算 0 → 返回空串。
fn trim_text_to_tokens(text: &str, max_tokens: usize) -> String {
    if max_tokens == 0 || text.is_empty() {
        return String::new();
    }
    if estimate_tokens(text) <= max_tokens {
        return text.to_string();
    }
    let max_chars = max_tokens.saturating_mul(2);
    let trimmed = truncate_at_boundary(text, max_chars);
    let mut out = ramaria_core::text::truncate_chars_bare(&trimmed, max_chars);
    while !out.is_empty() && estimate_tokens(&out) > max_tokens {
        out.pop();
    }
    out
}

// =========================================================
// 测试
// =========================================================

#[cfg(test)]
mod tests;
