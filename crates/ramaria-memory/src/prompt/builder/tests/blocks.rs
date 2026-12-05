//! crates/ramaria-memory/src/prompt/builder/tests/blocks.rs - 记忆与情境区块渲染
//!
//! 设计特点:
//! - 由 父测试模块 以 mod blocks; 收纳，经 use super::* 取用共享夹具与被测项。
//! - 用例为确定性断言，可离线运行。

use super::*;
use crate::chat::RecentMood;

// ---- Insight 块测试 ----

#[test]
fn insight_with_traits() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        traits: vec![
            make_test_trait("乐观", TraitLayer::Base, "总是看到积极的一面"),
            make_test_trait("好奇心强", TraitLayer::Primary, "对新鲜事物充满兴趣"),
        ],
        ..Default::default()
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    assert!(result.contains("基础性格"));
    assert!(result.contains("乐观"));
    assert!(result.contains("好奇心强"));
}

#[test]
fn insight_traits_disabled() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        traits: vec![make_test_trait("乐观", TraitLayer::Base, "积极")],
        ..Default::default()
    };
    let config = PromptConfig {
        include_traits: false,
        ..Default::default()
    };
    let result = assemble_prompt(&ctx, &config);
    assert!(!result.contains("乐观"));
}

/// 画像层无 active 条目：整段省略，不出现画像标题，也不出现占位文案。
#[test]
fn insight_traits_empty_omits_section() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        traits: Vec::new(),
        ..Default::default()
    };
    let config = PromptConfig::default();
    assert!(config.include_traits, "默认应开启画像注入");

    let result = assemble_prompt(&ctx, &config);

    assert!(
        !result.contains("## 性格"),
        "无标签时不应出现性格段: {result}"
    );
    assert!(!result.contains("性格画像"), "无标签时不应出现画像字样");
    assert!(!result.contains("暂无"), "无标签时不应出现占位文案");
}

/// 单条 active 标签：画像段存在并带出该标签。
#[test]
fn insight_single_active_trait_renders_section() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        traits: vec![make_test_trait(
            "乐观",
            TraitLayer::Base,
            "总是看到积极的一面",
        )],
        ..Default::default()
    };

    let result = assemble_prompt(&ctx, &PromptConfig::default());

    assert!(result.contains("## 性格"), "有 active 标签时应出现性格段");
    assert!(result.contains("乐观"));
}

#[test]
fn insight_with_facts() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        facts: vec![PersonaFact {
            id: 1,
            persona_uid: "char-0001".into(),
            field: ProfileField::Interests,
            content: "喜欢编程、阅读科幻小说".into(),
            source: ramaria_core::types::FactSource::Manual,
            status: ramaria_core::types::FactStatus::Active,
            tier: ramaria_core::types::FactTier::Stable,
            version_of: None,
            confidence: 1.0,
            keyword_hint: None,
            ref_event_id: None,
            ref_l1_id: None,
            created_at: 1000,
            occurred_at: None,
            updated_at: 1000,
        }],
        ..Default::default()
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    assert!(result.contains("## 关于对方"));
    assert!(result.contains("科幻小说"));
}

// ---- Statement 块测试 ----

#[test]
fn statement_with_examples() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        examples: vec![
            make_test_example("你好呀", "嗨！今天想聊点什么呢？😊"),
            make_test_example("你会编程吗？", "当然啦！Python 和 Rust 我都会～"),
        ],
        ..Default::default()
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    assert!(result.contains("## 对话示例"));
    assert!(result.contains("你好呀"));
    assert!(result.contains("😊"));
    assert!(result.contains("Rust"));
}

#[test]
fn statement_disabled() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        examples: vec![make_test_example("你好", "嗨")],
        ..Default::default()
    };
    let config = PromptConfig {
        include_examples: false,
        ..Default::default()
    };
    let result = assemble_prompt(&ctx, &config);
    assert!(!result.contains("## 对话示例"));
}

#[test]
fn statement_max_examples_limit() {
    let examples: Vec<PersonaExample> = (0..10)
        .map(|i| make_test_example(&format!("test{i}"), &format!("reply{i}")))
        .collect();
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        examples,
        ..Default::default()
    };
    let config = PromptConfig {
        max_examples: 3,
        ..Default::default()
    };
    let result = assemble_prompt(&ctx, &config);

    // 片段形态：无编号，仅前 3 条 reply 进入（同分稳定排序保输入序）
    assert!(result.contains("reply0"));
    assert!(result.contains("reply1"));
    assert!(result.contains("reply2"));
    assert!(!result.contains("reply3"));
    assert!(!result.contains("示例 1"), "新版片段形态无编号");
}

// ---- Memory 块测试 ----

#[test]
fn memory_with_rag_only() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        memory_context: Some("用户之前提到喜欢猫。".into()),
        ..Default::default()
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    // 无近期摘要 → 无历史对话提示
    assert!(result.contains("无历史对话"));
    // RAG 结果
    assert!(result.contains("喜欢猫"));
    assert!(result.contains("记忆（脉络层）"));
}

#[test]
fn memory_without_rag_shows_placeholder() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        memory_context: None,
        ..Default::default()
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    assert!(result.contains("无历史对话"));
    assert!(result.contains("无相关记忆"));
}

#[test]
fn memory_with_recent_summaries_and_rag() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        recent_session_summaries: vec![
            "讨论了Python异步编程和FastAPI的使用".to_string(),
            "完成了Rust项目的第一个crate发布".to_string(),
            "探讨了AI助手的记忆系统设计".to_string(),
        ],
        memory_context: Some("用户：喜欢猫，养了一只橘猫".into()),
        ..Default::default()
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    assert!(result.contains("近期对话脉络"));
    assert!(result.contains("Python异步编程"));
    assert!(result.contains("Rust项目"));
    assert!(result.contains("相关历史记忆"));
    assert!(result.contains("橘猫"));
    // 跨 session 叙事引导句（多条摘要 + 延续用途）
    assert!(result.contains("你和对方聊过："));
    assert!(result.contains("可据此继续话题"));
}

#[test]
fn memory_single_recent_summary() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        recent_session_summaries: vec!["讨论了天气和出行计划，决定周末去爬山".to_string()],
        ..Default::default()
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    assert!(result.contains("近期对话脉络"));
    assert!(result.contains("你和对方聊过："));
    assert!(result.contains("爬山"));
}

// ---- 跨 session 叙事引导句测试 ----

#[test]
fn cross_session_narrative_single() {
    let summaries = vec!["用户今天学习了Rust编程语言".to_string()];
    let narrative = build_cross_session_narrative(&summaries);
    assert!(narrative.contains("你和对方聊过："));
    assert!(narrative.contains("Rust编程"));
    assert!(!narrative.contains("次对话"));
    assert!(
        !narrative.contains("可据此继续话题"),
        "单条摘要不追加延续提示"
    );
}

#[test]
fn cross_session_narrative_multiple() {
    let summaries = vec![
        "探讨了AI助手的记忆系统".to_string(),
        "完成了Rust项目发布".to_string(),
        "讨论了Python异步编程".to_string(),
    ];
    let narrative = build_cross_session_narrative(&summaries);
    assert!(narrative.contains("你和对方聊过："));
    assert!(narrative.contains("可据此继续话题"), "多条摘要给出延续用途");
}

#[test]
fn cross_session_narrative_empty() {
    let summaries: Vec<String> = vec![];
    let narrative = build_cross_session_narrative(&summaries);
    assert!(narrative.is_empty());
}

/// 取单条摘要叙事的锚点部分（去掉固定前缀与结尾句号）。
fn single_topic(narrative: &str) -> &str {
    narrative
        .strip_prefix("你和对方聊过：")
        .and_then(|text| text.strip_suffix("。"))
        .expect("单条叙事引导句结构")
}

#[test]
fn cross_session_narrative_anchor_cuts_at_clause_boundary() {
    let summaries = vec![
        "今天讨论了项目延期，大家决定下周再评估；随后聊到周末爬山计划，气氛轻松。".to_string(),
    ];
    let narrative = build_cross_session_narrative(&summaries);
    let topic = single_topic(&narrative);

    assert_eq!(topic, "今天讨论了项目延期，大家决定下周再评估");
    assert!(!topic.contains("随后"), "锚点不应跨句带入下一话题");
    assert!(topic.chars().count() <= 30, "锚点超出长度上限");
    assert!(
        !topic.ends_with(&['，', '；', '、', ',', ';', '。'][..]),
        "锚点不应以句读结尾"
    );
}

#[test]
fn cross_session_narrative_anchor_stops_at_sentence_end() {
    let summaries = vec![
        "今天讨论了项目延期。大家决定下周再评估并调整排期，同时通知相关同事与客户，安排后续跟进。"
            .to_string(),
    ];
    let narrative = build_cross_session_narrative(&summaries);

    assert_eq!(single_topic(&narrative), "今天讨论了项目延期");
}

#[test]
fn cross_session_narrative_short_summary_drops_trailing_period() {
    let summaries = vec!["讨论了周末的爬山路线。".to_string()];
    let narrative = build_cross_session_narrative(&summaries);
    let topic = single_topic(&narrative);

    assert_eq!(topic, "讨论了周末的爬山路线");
    assert!(!topic.ends_with('。'));
}

#[test]
fn cross_session_narrative_anchor_hard_cuts_without_punctuation() {
    let summary = "一二三四五六七八九十".repeat(4);
    let narrative = build_cross_session_narrative(std::slice::from_ref(&summary));
    let topic = single_topic(&narrative);

    assert_eq!(topic.chars().count(), 30);
    assert_eq!(topic, summary.chars().take(30).collect::<String>());
}

#[test]
fn cross_session_narrative_short_summary_keeps_content() {
    let summaries = vec!["聊了聊最近的工作安排，".to_string()];
    let narrative = build_cross_session_narrative(&summaries);
    let topic = single_topic(&narrative);

    assert_eq!(topic, "聊了聊最近的工作安排");
}

// ---- Capacity 块测试 ----

#[test]
fn capacity_custom_boundary() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        knowledge_boundary: Some("你是一个精通 Rust 的专家，但不了解 Python。".into()),
        ..Default::default()
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    assert!(result.contains("精通 Rust"));
}

#[test]
fn capacity_disabled() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        ..Default::default()
    };
    let config = PromptConfig {
        include_knowledge_boundary: false,
        ..Default::default()
    };
    let result = assemble_prompt(&ctx, &config);

    assert!(!result.contains("知识边界"));
}

// ---- 当前语境块测试 ----

#[test]
fn context_with_weather() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        current_time_str: Some("2026-06-10".into()),
        weather: Some("晴，25°C".into()),
        ..Default::default()
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    assert!(result.contains("2026-06-10"));
    assert!(result.contains("当前时间"));
    assert!(result.contains("晴"));
}

#[test]
fn context_defaults_to_readable_time() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        ..Default::default()
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    assert!(result.contains("当前时间"));
    let after_time = result.split("当前时间：").nth(1).unwrap_or("");
    let time_part = after_time.lines().next().unwrap_or("");
    assert!(
        time_part.chars().filter(|c| c.is_ascii_digit()).count() <= 16,
        "时间部分不应是长整数时间戳: {time_part}"
    );
    assert!(time_part.contains('-'), "应包含日期连字符: {time_part}");
    assert!(time_part.contains(':'), "应包含时间冒号: {time_part}");
}

#[test]
fn context_with_last_active() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        current_time_str: Some("2026-06-16".into()),
        last_active_at: Some("2026-06-13 14:30".into()),
        ..Default::default()
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    assert!(result.contains("上次对话时间"));
    assert!(result.contains("2026-06-13"));
}

#[test]
fn context_with_recent_mood_positive() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        current_time_str: Some("2026-10-13 10:00".into()),
        recent_mood: Some(RecentMood::Positive),
        ..Default::default()
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    assert!(result.contains("近期状态：最近心情不错，语气可以轻快一些。"));
}

#[test]
fn context_with_recent_mood_negative() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        current_time_str: Some("2026-10-13 10:00".into()),
        recent_mood: Some(RecentMood::Negative),
        ..Default::default()
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    assert!(result.contains("近期状态：最近心情有些低落，语气放缓一些，别太跳脱。"));
}

/// 无方向（None）：不出现近期状态行（零输出，与既有语义一致）。
#[test]
fn context_without_recent_mood_has_no_line() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        current_time_str: Some("2026-10-13 10:00".into()),
        ..Default::default()
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    assert!(!result.contains("近期状态"), "无方向时不应产生近期状态行");
}

// ---- 完整装配 ----

#[test]
fn full_prompt_all_blocks() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        facts: vec![PersonaFact {
            id: 1,
            persona_uid: "char-0001".into(),
            field: ProfileField::Interests,
            content: "编程".into(),
            source: ramaria_core::types::FactSource::Manual,
            status: ramaria_core::types::FactStatus::Active,
            tier: ramaria_core::types::FactTier::Stable,
            version_of: None,
            confidence: 1.0,
            keyword_hint: None,
            ref_event_id: None,
            ref_l1_id: None,
            created_at: 1000,
            occurred_at: None,
            updated_at: 1000,
        }],
        traits: vec![make_test_trait("乐观", TraitLayer::Base, "积极")],
        examples: vec![make_test_example("你好", "嗨！")],
        recent_session_summaries: vec!["之前讨论了Rust编程".to_string()],
        memory_context: Some("用户：喜欢猫".into()),
        knowledge_boundary: Some("知识边界测试".into()),
        current_time_str: Some("2026-06-10".into()),
        last_active_at: Some("2026-06-08".into()),
        weather: Some("晴".into()),
        chat_style_rules: Some("测试回复规则".into()),
        utt_context: None,           // 默认无原文片段
        bridge_context: None,        // 默认无桥接内容
        behavior_decision: None,     // 默认无行为路由决策
        knowledge_facts: Vec::new(), // 默认无知识事实
        style_rule_text: None,       // 默认无自动风格规则（v1.6 语义等价）
        recent_mood: None,           // 默认无近期状态（未开启/无样本/中性）
        proactive_context: None,     // 默认非主动生成
        memory_units: Vec::new(),    // 默认无结构化记忆候选（走既有脉络层渲染）
    };
    let config = PromptConfig::default();
    let result = assemble_prompt(&ctx, &config);

    // CRISPE 框架所有块
    assert!(result.contains("小明"), "Role 块缺失");
    assert!(result.contains("## 对话示例"), "对话示例子段缺失");
    assert!(result.contains("近期对话脉络"), "Memory 近期对话脉络缺失");
    assert!(result.contains("相关历史记忆"), "Memory 相关历史记忆缺失");
    assert!(result.contains("知识边界"), "Capacity 知识边界缺失");
    assert!(result.contains("当前时间"), "语境块缺失");
    assert!(result.contains("测试回复规则"), "Experiment 块缺失");
    // 跨 session 上下文
    assert!(result.contains("Rust编程"), "近期摘要未注入");
    assert!(result.contains("上次对话时间"), "最后活跃时间未注入");
}
