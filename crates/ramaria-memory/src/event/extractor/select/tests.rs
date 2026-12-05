//! crates/ramaria-memory/src/event/extractor/select/tests.rs - 候选选择与展开映射单元测试
//!
//! 设计特点:
//! - 覆盖校验、两段去重、排序、上限截断与展开映射的纯函数行为。
//! - 用例不依赖 LLM/存储，输入为合成候选 JSON。

use super::super::parse::{CandidateJson, ExtractedEventJson};
use super::*;

// =========================================================
// 辅助
// =========================================================

/// 构造候选 JSON。
fn candidate(title: &str, summary: &str, sources: &[usize], confidence: f64) -> CandidateJson {
    CandidateJson {
        title: Some(title.to_string()),
        summary: Some(summary.to_string()),
        source_l1_indexes: sources.to_vec(),
        confidence: Some(confidence),
    }
}

/// 构造只含标题的展开结果。
fn expanded(title: &str) -> ExtractedEventJson {
    ExtractedEventJson {
        title: Some(title.to_string()),
        summary: Some(format!("{title}的展开描述")),
        keywords: None,
        participants: None,
        confidence: Some(0.9),
        salience: None,
        valence: None,
        presentation: None,
        share: None,
        attitude: None,
        motives: None,
    }
}

/// 候选标题序列。
fn titles(outcome: &SelectionOutcome) -> Vec<&str> {
    outcome
        .selected
        .iter()
        .map(|candidate| candidate.title.as_str())
        .collect()
}

// =========================================================
// 选择
// =========================================================

/// 7 条候选 → 选中 5 条，其余 2 条计入 dropped_cap。
#[test]
fn seven_candidates_are_capped_to_five() {
    let candidates: Vec<CandidateJson> = (0..7)
        .map(|i| {
            candidate(
                &format!("事件{i}"),
                &format!("摘要{i}"),
                &[1],
                0.9 - i as f64 * 0.1,
            )
        })
        .collect();

    let outcome = select_candidates(candidates, 3, 5);
    assert_eq!(outcome.candidate_count, 7);
    assert_eq!(outcome.selected.len(), 5);
    assert_eq!(outcome.dropped_cap, 2);
    assert_eq!(outcome.dropped_invalid, 0);
    assert_eq!(outcome.dropped_duplicate, 0);
}

/// 精确键与 bigram 近似重复都被去重，且不按 confidence 门槛过滤。
#[test]
fn duplicates_are_dropped_without_confidence_threshold() {
    let candidates = vec![
        candidate("项目延期", "项目延期到月底。", &[1], 0.9),
        // 仅排版差异 → 规范化精确键相同
        candidate("项目延期", "项目延期 到月底", &[1], 0.4),
        candidate(
            "晨跑计划",
            "用户打算坚持每天早起晨跑半小时再回家洗澡",
            &[2],
            0.9,
        ),
        // 末尾一字之差 + 同标题 → bigram Jaccard ≥ 0.85
        candidate(
            "晨跑计划",
            "用户打算坚持每天早起晨跑半小时再回家洗漱",
            &[2],
            0.3,
        ),
        // 低置信度但内容独立 → 保留（不做置信度门槛）
        candidate("低置信候选", "用户似乎打算参加读书会", &[3], 0.05),
    ];

    let outcome = select_candidates(candidates, 3, 5);
    assert_eq!(outcome.dropped_duplicate, 2);
    assert_eq!(outcome.dropped_invalid, 0);
    let selected = titles(&outcome);
    assert!(selected.contains(&"项目延期"));
    assert!(selected.contains(&"晨跑计划"));
    assert!(
        selected.contains(&"低置信候选"),
        "低置信度候选不应被过滤，实际 {selected:?}"
    );
}

/// 越界或空来源的候选被判无效；部分越界时只保留有效序号并去重。
#[test]
fn invalid_sources_are_dropped() {
    let mut candidates = vec![
        candidate("全部越界", "来源序号越界", &[0, 99], 0.8),
        candidate("无来源", "来源列表为空", &[], 0.8),
        candidate("部分越界", "部分来源有效", &[1, 99, 1, 2], 0.8),
        candidate("空标题", "标题为空时应无效", &[1], 0.8),
    ];
    candidates[3].title = Some("   ".to_string());

    let outcome = select_candidates(candidates, 3, 5);
    assert_eq!(outcome.dropped_invalid, 3);
    assert_eq!(titles(&outcome), vec!["部分越界"]);
    assert_eq!(
        outcome.selected[0].source_indexes,
        vec![1, 2],
        "有效来源应去重并保持出现顺序"
    );
}

/// 排序：来源数降序 → confidence 降序 → 原始顺序升序。
#[test]
fn ordering_prefers_sources_then_confidence_then_order() {
    let candidates = vec![
        candidate("A", "摘要A", &[1], 0.9),
        candidate("B", "摘要B", &[1, 2, 3], 0.2),
        candidate("C", "摘要C", &[1, 2], 0.4),
        candidate("D", "摘要D", &[1], 0.9),
        candidate("E", "摘要E", &[1], 0.8),
    ];

    let outcome = select_candidates(candidates, 3, 5);
    assert_eq!(
        titles(&outcome),
        vec!["B", "C", "A", "D", "E"],
        "来源数优先，同来源数按 confidence，再按原始顺序"
    );
}

/// 单条候选 → 一条选中。
#[test]
fn single_candidate_is_selected() {
    let outcome = select_candidates(vec![candidate("唯一候选", "单独一条", &[2], 0.7)], 3, 5);
    assert_eq!(outcome.selected.len(), 1);
    assert_eq!(outcome.selected[0].title, "唯一候选");
    assert_eq!(outcome.selected[0].source_indexes, vec![2]);
}

/// 空候选列表不产出选中，也不产生丢弃计数。
#[test]
fn empty_candidates_yield_empty_selection() {
    let outcome = select_candidates(Vec::new(), 3, 5);
    assert!(outcome.selected.is_empty());
    assert_eq!(outcome.candidate_count, 0);
    assert_eq!(outcome.dropped_cap, 0);
}

// =========================================================
// 候选块格式化
// =========================================================

/// 候选块按序编号并列出 1-based 来源序号。
#[test]
fn candidate_block_lists_position_and_sources() {
    let outcome = select_candidates(
        vec![
            candidate("项目延期", "需求变更导致延期", &[1, 3], 0.8),
            candidate("晨跑计划", "计划每周晨跑", &[2], 0.6),
        ],
        3,
        5,
    );
    let block = format_candidate_block(&outcome.selected);
    assert!(block.contains("[候选 1] 标题：项目延期"));
    assert!(block.contains("来源 L1：[1]、[3]"));
    assert!(block.contains("[候选 2] 标题：晨跑计划"));
    assert!(block.contains("来源 L1：[2]"));
}

// =========================================================
// 展开映射
// =========================================================

/// 数量一致 → 按位置对应，不使用标题匹配。
#[test]
fn expansion_maps_by_position_when_counts_match() {
    let outcome = select_candidates(
        vec![
            candidate("候选甲", "第一条", &[1], 0.8),
            candidate("候选乙", "第二条", &[2], 0.7),
        ],
        3,
        5,
    );
    let (items, fallback) = map_expansion(
        &outcome.selected,
        vec![expanded("完全不同的标题一"), expanded("完全不同的标题二")],
    );
    assert_eq!(fallback, 0);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].title.as_deref(), Some("完全不同的标题一"));
    assert_eq!(items[1].title.as_deref(), Some("完全不同的标题二"));
}

/// 数量不一致 → 按规范化标题匹配，未匹配候选合成事件并计数。
#[test]
fn expansion_matches_by_normalized_title_and_falls_back() {
    let outcome = select_candidates(
        vec![
            candidate("候选甲", "第一条", &[1], 0.8),
            candidate("候选乙", "第二条", &[2], 0.6),
            candidate("候选丙", "第三条", &[3], 0.4),
        ],
        3,
        5,
    );
    // 返回 2 条（少于选中 3 条）；标题含空白差异，应经规范化后匹配
    let (items, fallback) = map_expansion(
        &outcome.selected,
        vec![expanded(" 候选甲 "), expanded("候选丙")],
    );

    assert_eq!(fallback, 1, "未匹配的候选乙应合成事件");
    assert_eq!(items.len(), 3, "每条选中候选都要落一条事件");
    assert_eq!(items[0].title.as_deref(), Some(" 候选甲 "));
    assert_eq!(items[1].title.as_deref(), Some("候选乙"));
    assert_eq!(items[2].title.as_deref(), Some("候选丙"));

    // 合成事件保留候选骨架与候选置信度，其余字段留给 build_event 填默认
    assert_eq!(items[1].summary.as_deref(), Some("第二条"));
    assert_eq!(items[1].confidence, Some(0.6));
    assert!(items[1].motives.is_none());
}

/// 展开结果为空（解析失败/垃圾输出）→ 全部候选合成事件。
#[test]
fn expansion_garbage_falls_back_for_all_candidates() {
    let outcome = select_candidates(
        vec![
            candidate("候选甲", "第一条", &[1], 0.8),
            candidate("候选乙", "第二条", &[2], 0.7),
        ],
        3,
        5,
    );
    let (items, fallback) = map_expansion(&outcome.selected, Vec::new());
    assert_eq!(fallback, 2);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].title.as_deref(), Some("候选甲"));
    assert_eq!(items[1].title.as_deref(), Some("候选乙"));
}
