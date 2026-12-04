//! crates/ramaria-service/src/chat/context/tests.rs - 上下文素材与预算裁剪单元测试
//!
//! 设计特点:
//! - 由 `chat::context` 以 `#[cfg(test)] mod tests;` 收纳，保留私有访问
//! - 覆盖记忆/原文预算独立裁剪与检索查询清洗
//! - 纯函数断言，无 I/O

use super::*;

/// 摘要预算只裁摘要路：原文 600 字符不被 800 预算影响。
#[test]
fn memory_budget_clips_summary_only() {
    let memory = "摘".repeat(1000);
    let utt = "原".repeat(600);
    let (memory, utt) = clip_memory(Some(memory), Some(utt), Some(800), 1500);
    assert_eq!(memory.map_or(0, |text| text.chars().count()), 800);
    assert_eq!(utt.map_or(0, |text| text.chars().count()), 600);
}

/// 原文按 utt_budget 独立截断，摘要不受影响。
#[test]
fn utt_budget_clips_utt_only() {
    let memory = "摘".repeat(300);
    let utt = "原".repeat(600);
    let (memory, utt) = clip_memory(Some(memory), Some(utt), Some(800), 50);
    assert_eq!(memory.map_or(0, |text| text.chars().count()), 300);
    assert_eq!(utt.map_or(0, |text| text.chars().count()), 50);
}

/// 摘要预算 None：摘要原样保留，原文仍按 utt_budget 截断。
#[test]
fn none_memory_budget_keeps_summary() {
    let memory = "摘".repeat(1200);
    let utt = "原".repeat(600);
    let (memory, utt) = clip_memory(Some(memory), Some(utt), None, 200);
    assert_eq!(memory.map_or(0, |text| text.chars().count()), 1200);
    assert_eq!(utt.map_or(0, |text| text.chars().count()), 200);
}

// ---- 检索查询清洗 ----

/// 开头的题面时间前缀被剥离（含其后的前导空白）。
#[test]
fn strips_leading_question_time_prefix() {
    assert_eq!(
        strip_question_time_prefix("（提问时间：2025-06-15）我记得那次分享"),
        "我记得那次分享"
    );
    assert_eq!(
        strip_question_time_prefix("（提问时间：2025-06-15）  我记得那次分享"),
        "我记得那次分享"
    );
}

/// 无前缀的消息原样返回。
#[test]
fn keeps_message_without_prefix() {
    assert_eq!(
        strip_question_time_prefix("我记得那次分享"),
        "我记得那次分享"
    );
}

/// 前缀不在开头或未闭合时原样返回，不误伤正文。
#[test]
fn keeps_incomplete_or_embedded_prefix() {
    let embedded = "我记得（提问时间：2025-06-15）那次分享";
    assert_eq!(strip_question_time_prefix(embedded), embedded);
    let unclosed = "（提问时间：2025-06-15 我记得那次分享";
    assert_eq!(strip_question_time_prefix(unclosed), unclosed);
}

/// 题面只有前缀：返回空串，调用方按空查询跳过召回。
#[test]
fn prefix_only_message_becomes_empty() {
    assert_eq!(strip_question_time_prefix("（提问时间：2025-06-15）"), "");
}
