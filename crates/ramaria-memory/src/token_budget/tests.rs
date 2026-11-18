//! crates/ramaria-memory/src/token_budget/tests.rs - //! crates/ramaria-memory/src/token_budget.rs - Token 预算管理模块单元测试
//!
//! 设计特点:
//! - 位于 token_budget 模块内，经 use super::* 取用被测项（含私有项）。
//! - 由 token_budget.rs 以 #[cfg(test)] mod tests; 收纳，与生产代码物理隔离。
//! - 用例为确定性断言，可离线运行。
use super::*;

// ---- estimate_tokens ----

/// estimate_tokens 各输入参数化验证。
#[test]
fn estimate_tokens_cases() {
    // (input, expected)：CJK 按 2 字符/token，拉丁按 4 字符/token，向上取整
    let cases = [
        ("", 0),
        ("你好世界", 2),    // 4 CJK → 2
        ("Hello World", 3), // 11 latin → 3
        ("你好 World", 3),  // 2/2 + 6/4 = 1 + 2
        ("a", 1),
        ("中", 1),
    ];
    for (input, expected) in cases {
        assert_eq!(estimate_tokens(input), expected, "input={input:?}");
    }
    // 长文本应有合理的 token 数
    let text = "这是一段较长的中文文本用于测试token估算的准确性。".repeat(10);
    assert!(estimate_tokens(&text) > 50, "长文本应有合理的 token 数");
}

// ---- truncate_at_boundary ----

#[test]
fn truncate_within_limit_unchanged() {
    let text = "短文本。";
    let result = truncate_at_boundary(text, 100);
    assert_eq!(result, text);
}

#[test]
fn truncate_at_period() {
    let text = "第一句话。第二句话。第三句话。";
    let result = truncate_at_boundary(text, 10);
    // "第一句话。" = 5 chars → fits within 10
    assert!(result.ends_with('…'));
    assert!(result.starts_with("第一句话。"));
}

#[test]
fn truncate_at_newline() {
    let text = "第一行\n第二行\n第三行";
    let result = truncate_at_boundary(text, 8);
    assert!(result.ends_with('…'));
    assert!(result.contains("第一行\n"));
}

#[test]
fn truncate_no_boundary_falls_back_to_whitespace() {
    let text = "Hello World from Rust";
    // 24 chars, max 10 → "Hello Worl…" (last space after "Hello")
    let result = truncate_at_boundary(text, 10);
    assert!(result.ends_with('…'));
    assert!(result.starts_with("Hello"));
}

#[test]
fn truncate_no_boundary_no_whitespace() {
    let text = "abcdefghijklmnopqrstuvwxyz"; // no boundaries
    let result = truncate_at_boundary(text, 5);
    assert!(result.ends_with('…'));
    assert_eq!(result.chars().count(), 6); // 5 chars + '…'
}

// ---- 类型计数 ----

#[test]
fn char_type_counting() {
    let (cjk, latin, other) = count_char_types("你好World！");
    assert_eq!(cjk, 2); // "你好"
    assert_eq!(latin, 5); // "World"
    assert_eq!(other, 1); // "！" (fullwidth)
}

// ---- apply_token_budget ----

#[test]
fn budget_small_window_preserves_user_message() {
    let config = TokenBudgetConfig::new(500, 256);
    let system_prompt = "你是一个测试助手。";
    let memory = Some("相关记忆：用户之前提到过喜欢编程。");
    let history = vec![
        ChatMessage {
            role: ramaria_core::types::MessageRole::User,
            content: "你好".to_string(),
        },
        ChatMessage {
            role: ramaria_core::types::MessageRole::Assistant,
            content: "你好！有什么可以帮你的？".to_string(),
        },
    ];
    let user_message = "今天天气怎么样？";

    let result = apply_token_budget(system_prompt, memory, &history, user_message, &config);

    // 用户消息始终保留 → system_prompt 应存在
    assert!(!result.system_prompt.is_empty());
    // estimated_tokens 应在预算内
    assert!(
        result.estimated_tokens <= config.context_window,
        "estimated {} > {}",
        result.estimated_tokens,
        config.context_window
    );
}

#[test]
fn budget_large_window_preserves_all() {
    let config = TokenBudgetConfig::new(10000, 512);
    let system_prompt = "你是一个测试助手。";
    let memory = Some("相关记忆。");
    let history = vec![ChatMessage {
        role: ramaria_core::types::MessageRole::User,
        content: "你好".to_string(),
    }];
    let user_message = "测试消息";

    let result = apply_token_budget(system_prompt, memory, &history, user_message, &config);

    // 大窗口应保留所有内容
    assert_eq!(result.system_prompt, system_prompt);
    assert_eq!(result.memory_context.as_deref(), memory);
    assert_eq!(result.history.len(), 1);
}

#[test]
fn budget_trims_history_when_tight() {
    // 120 token 窗口，256 输出 → budget 不够
    let config = TokenBudgetConfig::new(120, 100);
    let system_prompt = "助手";
    let memory = None;
    let history = vec![
        ChatMessage {
            role: ramaria_core::types::MessageRole::User,
            content: "非常长的消息".repeat(20),
        },
        ChatMessage {
            role: ramaria_core::types::MessageRole::Assistant,
            content: "回复".to_string(),
        },
    ];
    let user_message = "hi";

    let result = apply_token_budget(system_prompt, memory, &history, user_message, &config);

    // output reserve + user + system consumes most of 120 → history should be empty
    assert!(
        result.history.is_empty() || result.history.len() < 2,
        "tight budget should trim history"
    );
    assert!(
        result.estimated_tokens <= config.context_window,
        "estimated {} > {}",
        result.estimated_tokens,
        config.context_window
    );
}

#[test]
fn budget_zero_history_budget() {
    // context_window(50) < output_reserve(256): unrealistic edge case
    // → flexible_budget = 0 → memory and history should be empty
    let config = TokenBudgetConfig::new(50, 256);
    let result = apply_token_budget(
        "助手",
        Some("记忆"),
        &[ChatMessage {
            role: ramaria_core::types::MessageRole::User,
            content: "旧消息".to_string(),
        }],
        "新消息",
        &config,
    );
    // flexible_budget = 0 → history and memory should be empty
    assert!(result.history.is_empty());
    assert!(result.memory_context.is_none());
    // Note: estimated_tokens may exceed context_window when output_reserve
    // alone is larger than the window — this is expected for the edge case.
}

// ---- 预算裁剪清单（dropped） ----

/// 三处内容都被裁剪：清单按 system_prompt → memory_context → history 排列，
/// history 下标升序，且与保留条数互补。
#[test]
fn budget_dropped_lists_all_trimmed_units_in_order() {
    let config = TokenBudgetConfig {
        system_prompt_reserve: 5,
        context_window: 100,
        max_output_tokens: 10,
    };
    let system_prompt = "系统提示".repeat(10);
    let memory = "记忆".repeat(150);
    let history: Vec<ChatMessage> = ["旧消息一", "旧消息二", "旧消息三", "旧消息四"]
        .into_iter()
        .map(|content| ChatMessage {
            role: ramaria_core::types::MessageRole::User,
            content: content.to_string(),
        })
        .collect();

    let result = apply_token_budget(&system_prompt, Some(&memory), &history, "你好", &config);

    assert_eq!(
        result.dropped.first().map(|d| d.kind),
        Some(BudgetDropKind::SystemPrompt)
    );
    assert_eq!(result.dropped[0].id, "system_prompt");
    assert!(
        result
            .dropped
            .iter()
            .any(|d| d.kind == BudgetDropKind::MemoryContext && d.id == "rag")
    );
    assert!(
        result.dropped.iter().all(|d| d.chars > 0),
        "只登记真实被裁掉的字符"
    );

    // history 只出现在尾部，且下标升序
    let first_history = result
        .dropped
        .iter()
        .position(|d| d.kind == BudgetDropKind::History)
        .expect("历史应被裁剪");
    assert!(
        result.dropped[first_history..]
            .iter()
            .all(|d| d.kind == BudgetDropKind::History)
    );
    let history_ids: Vec<usize> = result.dropped[first_history..]
        .iter()
        .map(|d| d.id.parse::<usize>().expect("history id 为入参下标"))
        .collect();
    assert!(
        history_ids.windows(2).all(|w| w[0] < w[1]),
        "history 下标应升序: {history_ids:?}"
    );
    assert_eq!(history_ids.len() + result.history.len(), history.len());
}

/// 记忆与历史预算为 0：记忆整段记一条，历史全部记入且下标升序。
#[test]
fn budget_dropped_records_zero_budget_units() {
    // 固定预留（output 256 + 用户消息）已超出窗口 → 记忆与历史预算为 0
    let config = TokenBudgetConfig::new(50, 256);
    let memory = "记忆内容";
    let history: Vec<ChatMessage> = ["旧一", "旧二"]
        .into_iter()
        .map(|content| ChatMessage {
            role: ramaria_core::types::MessageRole::Assistant,
            content: content.to_string(),
        })
        .collect();

    let result = apply_token_budget("助手", Some(memory), &history, "新消息", &config);

    assert!(result.memory_context.is_none());
    assert!(result.history.is_empty());

    let rag = result
        .dropped
        .iter()
        .find(|d| d.kind == BudgetDropKind::MemoryContext)
        .expect("记忆应整段丢弃");
    assert_eq!(rag.id, "rag");
    assert_eq!(rag.chars, memory.chars().count());

    let history_ids: Vec<&str> = result
        .dropped
        .iter()
        .filter(|d| d.kind == BudgetDropKind::History)
        .map(|d| d.id.as_str())
        .collect();
    assert_eq!(history_ids, ["0", "1"]);
    assert!(
        result
            .dropped
            .iter()
            .all(|d| d.kind != BudgetDropKind::SystemPrompt),
        "短系统提示不应被裁"
    );
}

#[test]
fn estimate_tokens_english_text() {
    let text =
        "The quick brown fox jumps over the lazy dog. This is a longer sentence for testing.";
    let tokens = estimate_tokens(text);
    // 87 chars mostly latin → ~87/4 ≈ 22 tokens
    assert!((15..=30).contains(&tokens), "got {tokens}");
}

// ---- 注入协调预算（allocate_injection_budget） ----

/// 构造启用/停用 + 指定总池上限的协调配置。
fn cfg(enabled: bool, max_tokens: usize) -> InjectionBudgetConfig {
    InjectionBudgetConfig {
        enabled,
        max_injection_tokens: max_tokens,
        ..Default::default()
    }
}

/// 固定 3 token 的中文测试段（6 汉字 ≈ 3 token）。
fn zh3(text: &str, slot: InjectionSlot) -> (InjectionSlot, String) {
    assert_eq!(text.chars().count(), 6, "helper 需要 6 汉字段: {text}");
    (slot, text.to_string())
}

#[test]
fn coordinated_disabled_keeps_everything_unchanged() {
    // enabled=false（回退路径的防御）：不做任何裁剪，原样保留
    let layers = vec![
        zh3("行为规则文本", InjectionSlot::Behavior),
        zh3("知识卡片内容", InjectionSlot::Knowledge),
        zh3("表达风格示例", InjectionSlot::Style),
        zh3("脉络最近摘要", InjectionSlot::Memory),
    ];
    let out = allocate_injection_budget(&layers, Some("记忆摘要内容"), &cfg(false, 4));
    assert_eq!(out.kept, layers, "关闭时各层原样保留");
    assert_eq!(out.memory_context.as_deref(), Some("记忆摘要内容"));
    assert!(out.dropped.is_empty());
    assert!(!out.fallback_truncated);
    // 关闭时池统计 = 非行为层 + RAG（仅统计口径，不参与裁剪）
    assert_eq!(out.pool_tokens, 12);
    assert_eq!(out.injected_tokens, 15);
}

/// 行为层是固定块：不计入池、永不进入丢弃清单。
#[test]
fn coordinated_behavior_layer_is_fixed_and_never_dropped() {
    let layers = vec![
        zh3("行为规则文本", InjectionSlot::Behavior),
        zh3("知识卡片内容", InjectionSlot::Knowledge),
    ];
    // 池预算 1：行为块仍完整保留，知识块走兜底截断
    let out = allocate_injection_budget(&layers, None, &cfg(true, 1));
    assert_eq!(
        out.kept[0],
        (InjectionSlot::Behavior, "行为规则文本".to_string()),
        "行为块始终完整保留"
    );
    assert!(out.pool_tokens <= 1, "池内不超预算: {}", out.pool_tokens);
    assert!(!out.dropped.contains(&InjectionSlot::Behavior));
    assert_eq!(out.injected_tokens, 3 + out.pool_tokens);
}

#[test]
fn coordinated_within_budget_keeps_all() {
    let layers = vec![
        zh3("行为规则文本", InjectionSlot::Behavior),
        zh3("知识卡片内容", InjectionSlot::Knowledge),
        zh3("表达风格示例", InjectionSlot::Style),
        zh3("脉络最近摘要", InjectionSlot::Memory),
    ];
    // 可裁项各 3 token（3 层 + RAG = 12）→ 池 15 足以全部保留
    let out = allocate_injection_budget(&layers, Some("记忆摘要内容"), &cfg(true, 15));
    assert_eq!(out.kept.len(), 4);
    assert!(out.memory_context.is_some());
    assert!(out.dropped.is_empty());
    assert_eq!(out.pool_tokens, 12);
    assert_eq!(out.injected_tokens, 15);
}

#[test]
fn coordinated_over_budget_drops_lowest_priority_first() {
    // 默认 order：rag > behavior > knowledge > style > memory；behavior 固定不占池
    // 池 9 → rag + knowledge + style 恰好装满；memory 先被丢
    let layers = vec![
        zh3("行为规则文本", InjectionSlot::Behavior),
        zh3("知识卡片内容", InjectionSlot::Knowledge),
        zh3("表达风格示例", InjectionSlot::Style),
        zh3("脉络最近摘要", InjectionSlot::Memory),
    ];
    let out = allocate_injection_budget(&layers, Some("记忆摘要内容"), &cfg(true, 9));
    let slots: Vec<InjectionSlot> = out.kept.iter().map(|(s, _)| *s).collect();
    assert_eq!(
        slots,
        vec![
            InjectionSlot::Behavior,
            InjectionSlot::Knowledge,
            InjectionSlot::Style
        ],
        "行为固定保留，池内按优先级保留（RAG 走 memory_context 独立通道）"
    );
    assert_eq!(
        out.dropped,
        vec![InjectionSlot::Memory],
        "低优先通道先被整块丢弃"
    );
    assert_eq!(out.memory_context.as_deref(), Some("记忆摘要内容"));
    assert_eq!(out.pool_tokens, 9, "池内 ≤ 预算");
    assert_eq!(out.injected_tokens, 12, "总量 = 行为块 + 池内");
}

#[test]
fn coordinated_custom_order_and_unlisted_drop_first() {
    // order = [style, memory, rag]；knowledge 未列出 → 最先被丢；behavior 固定不占池
    let mut c = cfg(true, 9);
    c.order = vec![
        InjectionSlot::Style,
        InjectionSlot::Memory,
        InjectionSlot::Rag,
    ];
    let layers = vec![
        zh3("行为规则文本", InjectionSlot::Behavior),
        zh3("知识卡片内容", InjectionSlot::Knowledge),
        zh3("表达风格示例", InjectionSlot::Style),
        zh3("脉络最近摘要", InjectionSlot::Memory),
    ];
    let out = allocate_injection_budget(&layers, Some("记忆摘要内容"), &c);
    let slots: Vec<InjectionSlot> = out.kept.iter().map(|(s, _)| *s).collect();
    assert_eq!(
        slots,
        vec![
            InjectionSlot::Behavior,
            InjectionSlot::Style,
            InjectionSlot::Memory
        ],
        "列出的高优先注入块保留（RAG 走 memory_context 独立通道）"
    );
    assert_eq!(
        out.dropped,
        vec![InjectionSlot::Knowledge],
        "未列出通道比所有列出通道更低优先"
    );
    assert_eq!(out.memory_context.as_deref(), Some("记忆摘要内容"));
    assert_eq!(out.pool_tokens, 9);
    assert_eq!(out.injected_tokens, 12);
}

#[test]
fn coordinated_pool_never_exceeds_budget_across_budget_levels() {
    // 各层/rag 长度不等（中英混合），遍历预算档位断言池内注入 ≤ 预算
    let layers = vec![
        (
            InjectionSlot::Behavior,
            "行为规则：共情优先、避免说教、简短回应。".to_string(),
        ),
        (
            InjectionSlot::Knowledge,
            "对方喜欢科幻电影与编程，最近在学习 Rust。".to_string(),
        ),
        (
            InjectionSlot::Style,
            "Hello World! 语气轻松活泼一些。".to_string(),
        ),
        (
            InjectionSlot::Memory,
            "上次聊了出行计划，气氛轻松愉快。".to_string(),
        ),
    ];
    let rag = "用户提到喜欢猫，养了一只橘猫，最近想换工作。";
    let pool_total = layers[1..]
        .iter()
        .map(|(_, c)| estimate_tokens(c))
        .sum::<usize>()
        + estimate_tokens(rag);
    let behavior_tokens = estimate_tokens(&layers[0].1);

    for budget in [0usize, 1, 3, 5, 10, 20, 50, 1000] {
        let out = allocate_injection_budget(&layers, Some(rag), &cfg(true, budget));
        assert!(
            out.pool_tokens <= budget,
            "池内注入 {} > 预算 {budget}",
            out.pool_tokens
        );
        assert_eq!(
            out.injected_tokens,
            behavior_tokens + out.pool_tokens,
            "总量 = 固定行为块 + 池内"
        );
        assert!(
            out.kept
                .iter()
                .any(|(slot, _)| *slot == InjectionSlot::Behavior),
            "行为块任何预算下都保留"
        );
        if budget == 0 {
            assert_eq!(out.pool_tokens, 0);
            assert!(out.memory_context.is_none());
        }
        if budget >= pool_total {
            assert!(out.dropped.is_empty(), "大预算不应丢弃");
        }
    }
}

#[test]
fn coordinated_zero_budget_keeps_behavior_only() {
    let layers = vec![
        zh3("行为规则文本", InjectionSlot::Behavior),
        zh3("脉络最近摘要", InjectionSlot::Memory),
    ];
    let out = allocate_injection_budget(&layers, Some("记忆摘要内容"), &cfg(true, 0));
    assert_eq!(out.kept.len(), 1, "预算 0 仅保留固定行为块");
    assert_eq!(out.kept[0].0, InjectionSlot::Behavior);
    assert!(out.memory_context.is_none());
    assert_eq!(out.pool_tokens, 0);
    assert_eq!(out.injected_tokens, 3);
    assert_eq!(
        out.dropped,
        vec![InjectionSlot::Memory],
        "预算 0 → 可裁通道全部丢弃"
    );
}

#[test]
fn coordinated_empty_contents_skipped_without_dropping() {
    let layers = vec![
        (InjectionSlot::Behavior, "   ".to_string()),
        (InjectionSlot::Knowledge, String::new()),
    ];
    let out = allocate_injection_budget(&layers, Some("   "), &cfg(true, 100));
    assert!(out.kept.is_empty(), "空白注入块不占预算");
    assert!(out.memory_context.is_none(), "空白 RAG 视为无注入");
    assert!(out.dropped.is_empty());
    assert_eq!(out.pool_tokens, 0);
    assert_eq!(out.injected_tokens, 0);
}

#[test]
fn coordinated_rag_dropped_when_low_priority_and_over_budget() {
    // rag 未列入 order → 低优先；池预算只够已列出的知识层 → rag 被整体丢弃
    let mut c = cfg(true, 3);
    c.order = vec![InjectionSlot::Knowledge];
    let layers = vec![zh3("知识卡片内容", InjectionSlot::Knowledge)];
    let out = allocate_injection_budget(&layers, Some("记忆摘要内容"), &c);
    assert_eq!(out.kept, layers, "知识层保留");
    assert!(out.memory_context.is_none(), "RAG 被整块丢弃");
    assert_eq!(out.dropped, vec![InjectionSlot::Rag]);
    assert_eq!(out.pool_tokens, 3);
}

#[test]
fn coordinated_single_huge_layer_fallback_truncation() {
    // 唯一可裁高优先通道单块超总池 → 兜底句子边界截断，池内估算 ≤ 预算
    let mut c = cfg(true, 10);
    c.order = vec![InjectionSlot::Knowledge];
    let huge = "知识卡片".to_string() + &"共情回应注意语气自然避免机械说教。".repeat(10);
    assert!(estimate_tokens(&huge) > 10, "构造应超预算");
    let layers = vec![(InjectionSlot::Knowledge, huge)];
    let out = allocate_injection_budget(&layers, None, &c);
    assert!(out.fallback_truncated, "单块超池触发兜底截断");
    assert_eq!(out.kept.len(), 1);
    let kept_tokens = estimate_tokens(&out.kept[0].1);
    assert!(kept_tokens <= 10, "兜底截断后 {kept_tokens} ≤ 预算");
    assert!(out.pool_tokens <= 10);
    assert!(out.dropped.is_empty(), "最高优先兜底不算丢弃");
}

#[test]
fn coordinated_rag_independent_cap_trims_first() {
    // max_rag_tokens > 0：先做 RAG 独立上限截断，再入总池
    let mut c = cfg(true, 100);
    c.max_rag_tokens = 6;
    let long_rag = "一二三四五六七八九十甲乙丙丁戊己庚辛壬癸子丑寅卯".to_string();
    assert!(estimate_tokens(&long_rag) > 6);
    let out = allocate_injection_budget(&[], Some(&long_rag), &c);
    let rag = out.memory_context.expect("RAG 截断保留");
    assert!(!rag.is_empty());
    assert!(
        estimate_tokens(&rag) <= 6,
        "RAG 独立上限截断: {}",
        estimate_tokens(&rag)
    );
    assert!(out.fallback_truncated);
}

#[test]
fn coordinated_utf8_multibyte_safe_on_truncation() {
    // UTF-8 多字节（emoji）裁剪不 panic、结果合法且不超预算换算字符
    let mut c = cfg(true, 4);
    c.order = vec![InjectionSlot::Memory];
    let emoji = "😀😀😀😀😀😀😀😀😀😀".to_string();
    assert!(estimate_tokens(&emoji) > 4);
    let layers = vec![(InjectionSlot::Memory, emoji.clone())];
    let out = allocate_injection_budget(&layers, None, &c);
    assert!(out.fallback_truncated);
    let kept = out.kept.first().map(|(_, t)| t.as_str()).unwrap_or("");
    assert!(!kept.is_empty());
    assert!(
        kept.chars().count() <= 8,
        "字符安全截断（≤ 预算×2 chars）: {}",
        kept
    );
    assert!(estimate_tokens(kept) <= 4, "估算 ≤ 预算");
    assert!(out.pool_tokens <= 4);
    // 输入保持合法（无中间 panic、无替换符）
    assert!(!kept.contains('\u{FFFD}'), "不应产生替换符");
}
