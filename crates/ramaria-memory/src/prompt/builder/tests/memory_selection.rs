//! crates/ramaria-memory/src/prompt/builder/tests/memory_selection.rs - 脉络层候选选择与分流渲染
//!
//! 设计特点:
//! - 覆盖选择路径的分流渲染（召回进 memory_context、脉络进系统提示）与旧路径等价
//! - 覆盖剩余预算对桥接/原文片段的整块约束与脉络占位条件
//! - 全部为确定性字符串断言，无 I/O、无 mock

use super::*;
use crate::prompt::memory_select::{MemoryUnit, MemoryUnitKind};

/// 构造候选单元（时间固定，顺序由分值与长度决定）。
fn unit(kind: MemoryUnitKind, id: &str, text: &str, score: f64) -> MemoryUnit {
    MemoryUnit {
        kind,
        id: id.to_string(),
        text: text.to_string(),
        score,
        created_at: 0,
    }
}

/// 选择路径：L1/L2 进 `memory_context`，脉络进系统提示，系统提示不再出现相关记忆子段与占位。
#[test]
fn selected_units_split_between_memory_context_and_prompt() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        memory_units: vec![
            unit(
                MemoryUnitKind::L2Event,
                "L2:1",
                "(L2) 完成了迁移项目 [score=0.90]",
                0.9,
            ),
            unit(
                MemoryUnitKind::L1Summary,
                "L1:aaa",
                "(L1) 聊过周末计划 [score=0.50]",
                0.5,
            ),
            unit(
                MemoryUnitKind::RecentNarrative,
                "L1:bbb",
                "下午 — 聊了旅行安排。",
                0.8,
            ),
        ],
        ..Default::default()
    };

    let built = assemble_prompt_with_memory(&ctx, &PromptConfig::default());

    let memory = built.memory_context.expect("召回单元应进入 memory_context");
    assert!(memory.starts_with("[相关记忆]"), "召回文本带段落标题");
    // 层内归一后 L1/L2 各自取本层最大分，跨层顺序不再固定为 L2 优先；
    // 本用例只断言两类召回单元都进入 memory_context。
    assert!(
        memory.contains("(L2) 完成了迁移项目"),
        "L2 事件进入召回通道: {memory}"
    );
    assert!(
        memory.contains("(L1) 聊过周末计划"),
        "L1 摘要进入召回通道: {memory}"
    );

    assert!(
        built.system_prompt.contains("## 近期对话脉络"),
        "脉络单元进系统提示"
    );
    assert!(built.system_prompt.contains("聊了旅行安排"));
    assert!(
        !built.system_prompt.contains("## 相关历史记忆"),
        "选择路径不再渲染相关记忆子段"
    );
    assert!(
        !built.system_prompt.contains("（无相关记忆）"),
        "有候选时不渲染无相关记忆占位"
    );
    assert!(
        !built.system_prompt.contains("完成了迁移项目"),
        "召回单元不在系统提示重复出现"
    );
}

/// 旧路径：候选为空时相关记忆子段与占位保持原样，且不产生 `memory_context`。
#[test]
fn legacy_path_keeps_rag_subsection_and_returns_no_memory_context() {
    let mut ctx = make_full_ctx();
    ctx.memory_units = Vec::new();

    let built = assemble_prompt_with_memory(&ctx, &PromptConfig::default());

    assert!(built.memory_context.is_none(), "旧路径不产生召回通道");
    assert!(built.system_prompt.contains("## 相关历史记忆"));
    assert!(built.system_prompt.contains("相关历史记忆内容"));

    let empty = PromptContext {
        persona: Some(make_test_persona()),
        ..Default::default()
    };
    let built = assemble_prompt_with_memory(&empty, &PromptConfig::default());
    assert!(
        built.system_prompt.contains("（无相关记忆）"),
        "无召回时旧路径保留占位"
    );
}

/// 剩余预算同时约束桥接与原文片段：桥接整段、原文跳过放不下的块且不截半。
#[test]
fn remaining_budget_gates_bridge_and_utt_without_half_blocks() {
    let long_unit = "（L2）迁移项目摘要正文".repeat(2);
    let kept_block = "原".repeat(40);
    let skipped_block = "文".repeat(40);
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        memory_units: vec![unit(MemoryUnitKind::L2Event, "L2:1", &long_unit, 1.0)],
        bridge_context: Some("上一段末尾".to_string()),
        utt_context: Some(format!("{kept_block}\n\n{skipped_block}")),
        ..Default::default()
    };
    let config = PromptConfig {
        memory_layer_budget_chars: Some(100),
        ..Default::default()
    };

    let built = assemble_prompt_with_memory(&ctx, &config);

    assert!(built.memory_context.is_some());
    assert!(
        built.system_prompt.contains("上一段末尾"),
        "桥接整段放得下时应完整保留"
    );
    assert!(
        built.system_prompt.contains(&kept_block),
        "首个原文块放得下时应完整保留"
    );
    assert!(
        !built.system_prompt.contains(&skipped_block),
        "放不下的原文块整块跳过，不截半"
    );
}

/// 预算耗尽：低收益单元不出现；脉络候选全被挤掉时放占位，且仅剩占位时不产生记忆段。
#[test]
fn exhausted_budget_drops_units_and_uses_narrative_placeholder() {
    let narrative = "近期脉络摘要正文".repeat(4);
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        memory_units: vec![unit(
            MemoryUnitKind::RecentNarrative,
            "L1:ccc",
            &narrative,
            1.0,
        )],
        bridge_context: Some("尾".to_string()),
        ..Default::default()
    };
    let config = PromptConfig {
        memory_layer_budget_chars: Some(20),
        ..Default::default()
    };

    let built = assemble_prompt_with_memory(&ctx, &config);

    assert!(built.memory_context.is_none(), "脉络单元不进召回通道");
    assert!(
        !built.system_prompt.contains(&narrative),
        "超预算单元不入选"
    );
    assert!(
        built.system_prompt.contains("（无历史对话）"),
        "有脉络候选但全被挤掉时放占位"
    );
    assert!(built.system_prompt.contains("尾"), "桥接仍在剩余预算内注入");

    // 无桥接/原文且召回全被挤掉 → 整段记忆不产生（占位本身不算内容）
    let solo = PromptContext {
        persona: Some(make_test_persona()),
        memory_units: vec![unit(
            MemoryUnitKind::RecentNarrative,
            "L1:ccc",
            &narrative,
            1.0,
        )],
        ..Default::default()
    };
    let built = assemble_prompt_with_memory(&solo, &config);
    assert!(
        !built.system_prompt.contains("# 记忆（脉络层）"),
        "无任何可注入内容时不产生记忆段"
    );
}

// =========================================================
// L1 区间原文片段
// =========================================================

/// 选中片段时原文子段只放片段，utt 块不再注入。
#[test]
fn selected_excerpt_replaces_utt_context() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        memory_units: vec![unit(
            MemoryUnitKind::L1Excerpt,
            "L1:a#excerpt",
            "[2026-11-16 21:00] 小明: 片段原文",
            0.9,
        )],
        utt_context: Some("兜底原文块".to_string()),
        ..Default::default()
    };

    let built = assemble_prompt_with_memory(&ctx, &PromptConfig::default());

    assert!(built.system_prompt.contains("## 原文片段"));
    assert!(
        built.system_prompt.contains("片段原文"),
        "选中片段应渲染: {}",
        built.system_prompt
    );
    assert!(
        !built.system_prompt.contains("兜底原文块"),
        "有片段时不注入 utt 块"
    );
}

/// 片段候选全部超预算 → 未入选，utt 块按剩余预算兜底。
#[test]
fn unselected_excerpt_falls_back_to_utt_context() {
    let excerpt = "片".repeat(200);
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        memory_units: vec![unit(
            MemoryUnitKind::L1Excerpt,
            "L1:a#excerpt",
            &excerpt,
            0.9,
        )],
        utt_context: Some("兜底原文块".to_string()),
        ..Default::default()
    };
    let config = PromptConfig {
        memory_layer_budget_chars: Some(100),
        ..Default::default()
    };

    let built = assemble_prompt_with_memory(&ctx, &config);

    assert!(!built.system_prompt.contains(&excerpt), "超预算片段不入选");
    assert!(
        built.system_prompt.contains("兜底原文块"),
        "片段未入选时 utt 块兜底"
    );
}

/// 原文通道关闭：片段与 utt 块都不出现。
#[test]
fn disabled_utt_drops_excerpt_and_utt() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        memory_units: vec![unit(
            MemoryUnitKind::L1Excerpt,
            "L1:a#excerpt",
            "片段原文",
            0.9,
        )],
        utt_context: Some("兜底原文块".to_string()),
        ..Default::default()
    };
    let config = PromptConfig {
        include_utt: false,
        ..Default::default()
    };

    let built = assemble_prompt_with_memory(&ctx, &config);

    assert!(!built.system_prompt.contains("片段原文"));
    assert!(!built.system_prompt.contains("兜底原文块"));
    assert!(!built.system_prompt.contains("## 原文片段"));
}

/// 同分时摘要优先入选；预算足够时摘要与片段同时出现且分流正确。
#[test]
fn equal_score_summary_and_excerpt_split_channels() {
    let ctx = PromptContext {
        persona: Some(make_test_persona()),
        memory_units: vec![
            unit(MemoryUnitKind::L1Summary, "L1:a", "(L1) 摘要行", 0.5),
            unit(MemoryUnitKind::L1Excerpt, "L1:a#excerpt", "片段原文", 0.5),
        ],
        ..Default::default()
    };

    let built = assemble_prompt_with_memory(&ctx, &PromptConfig::default());

    let memory = built.memory_context.expect("摘要应进 memory_context");
    assert!(memory.contains("摘要行"), "摘要进召回通道: {memory}");
    assert!(!memory.contains("片段原文"), "片段不进召回通道: {memory}");
    assert!(
        built.system_prompt.contains("片段原文"),
        "片段进系统提示原文子段"
    );
}
