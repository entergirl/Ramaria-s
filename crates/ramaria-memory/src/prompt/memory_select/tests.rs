//! crates/ramaria-memory/src/prompt/memory_select/tests.rs - 脉络层单元选择单元测试
//!
//! 设计特点:
//! - 覆盖收益排序、分类归一、同分决胜与同标识去重、整块取舍与预算边界
//! - 全部为纯函数断言，无 I/O、无 mock，失败即可定位到选择算法

use super::*;
use crate::recall::RecallHit;

/// 构造候选单元（时间固定，同分决胜的 `created_at` 由用例按需改写）。
fn unit(kind: MemoryUnitKind, id: &str, text: &str, score: f64) -> MemoryUnit {
    MemoryUnit {
        kind,
        id: id.to_string(),
        text: text.to_string(),
        score,
        created_at: 0,
    }
}

/// 入选单元标识（按选择顺序）。
fn selected_ids(selection: &MemorySelection) -> Vec<&str> {
    selection
        .units
        .iter()
        .map(|unit| unit.id.as_str())
        .collect()
}

// =========================================================
// 收益排序与分类归一
// =========================================================

/// 同类单元按 `归一化分 / sqrt(计费字符)` 排序：短单元优先，长单元后置。
#[test]
fn orders_by_normalized_gain_per_char() {
    let long = "长".repeat(100);
    let units = vec![
        unit(MemoryUnitKind::L1Summary, "L1:a", "abcd", 1.0),
        unit(MemoryUnitKind::L1Summary, "L1:b", &long, 1.0),
        unit(MemoryUnitKind::L1Summary, "L1:c", "abcdefgh", 0.5),
    ];

    let selection = select_memory_units(&units, 1000);

    assert_eq!(selected_ids(&selection), vec!["L1:a", "L1:c", "L1:b"]);
}

/// 层内归一：L1 / L2 / 脉络各自除以本层最大分后同长度同分并列 → 按 L2 > L1 > 脉络决胜。
///
/// 旧：单层共用分母（L1+L2 取同一召回最大值）时，L1 的 0.1 会被 L2 的 100 压到 0.001，
/// 排序为 L2、脉络、L1；新：层内归一后 L1 取本层最大值得 1.0，排序为 L2、L1、脉络。
#[test]
fn normalizes_within_class_before_ranking() {
    let units = vec![
        unit(MemoryUnitKind::L1Summary, "L1:a", "abcd", 0.1),
        unit(MemoryUnitKind::L2Event, "L2:1", "abcd", 100.0),
        unit(MemoryUnitKind::RecentNarrative, "L1:c", "abcd", 1.0),
    ];

    let selection = select_memory_units(&units, 1000);

    assert_eq!(selected_ids(&selection), vec!["L2:1", "L1:a", "L1:c"]);
}

/// 归因指标：层内归一让同一批候选中的 L1 入选条数上升。
///
/// 旧：单层共用分母时 L1（0.1）远低于 L2 分母（100），2 条预算入选 L2 + 脉络，L1 = 0；
/// 新：层内归一后 L1 归一分为 1.0，2 条预算入选 L2 + L1，L1 = 1。
#[test]
fn layer_normalization_can_raise_selected_l1_count() {
    let units = vec![
        unit(MemoryUnitKind::L1Summary, "L1:a", "abcd", 0.1),
        unit(MemoryUnitKind::L2Event, "L2:1", "abcd", 100.0),
        unit(MemoryUnitKind::RecentNarrative, "L1:c", "abcd", 1.0),
    ];

    // 每条正文 4 字 + 4 字符渲染开销 = 8；预算 16 恰好容纳 2 条。
    let legacy = select_memory_units_shared_recall(&units, 16);
    let current = select_memory_units(&units, 16);

    let legacy_l1 = legacy
        .units
        .iter()
        .filter(|unit| unit.kind == MemoryUnitKind::L1Summary)
        .count();
    let current_l1 = current
        .units
        .iter()
        .filter(|unit| unit.kind == MemoryUnitKind::L1Summary)
        .count();

    assert_eq!(legacy_l1, 0, "旧共用分母：L1 被 L2 分母压低，不入前 2");
    assert_eq!(current_l1, 1, "层内归一：L1 进入前 2");
    assert!(current_l1 > legacy_l1, "归因指标应显示 L1 入选条数可能上升");
    assert_eq!(selected_ids(&current), vec!["L2:1", "L1:a"]);
}

/// 同分同长度按 `created_at` 降序、`id` 升序决胜。
#[test]
fn breaks_ties_by_time_then_id() {
    let mut older = unit(MemoryUnitKind::L1Summary, "L1:a", "abcd", 1.0);
    older.created_at = 10;
    let mut newer = unit(MemoryUnitKind::L1Summary, "L1:b", "abcd", 1.0);
    newer.created_at = 20;

    let selection = select_memory_units(&[older, newer], 1000);

    assert_eq!(selected_ids(&selection), vec!["L1:b", "L1:a"]);
}

// =========================================================
// 同标识去重
// =========================================================

/// 同标识去重：L1 摘要优先于近期脉络；同类保留原始分更高者，仍相同保留先出现者。
#[test]
fn dedups_same_id_preferring_l1_summary() {
    let units = vec![
        unit(MemoryUnitKind::RecentNarrative, "L1:x", "脉络行", 9.0),
        unit(MemoryUnitKind::L1Summary, "L1:x", "摘要行", 0.2),
        unit(MemoryUnitKind::L1Summary, "L1:x", "后到的摘要", 0.2),
        unit(MemoryUnitKind::L2Event, "L2:7", "事件一", 0.3),
        unit(MemoryUnitKind::L2Event, "L2:7", "事件二", 0.5),
    ];

    let selection = select_memory_units(&units, 1000);

    assert_eq!(selection.units.len(), 2, "每个标识只保留一个单元");
    let texts: Vec<&str> = selection.units.iter().map(|u| u.text.as_str()).collect();
    assert!(
        texts.contains(&"摘要行"),
        "同标识应保留 L1 摘要且取先出现者"
    );
    assert!(texts.contains(&"事件二"), "同类应保留原始分更高者");
}

// =========================================================
// 召回命中映射
// =========================================================

/// 构造召回命中（分值 / 时间固定，只关心层与正文映射）。
fn hit(layer: &str, id: &str, text: &str) -> RecallHit {
    RecallHit {
        layer: layer.to_string(),
        id: id.to_string(),
        text: text.to_string(),
        score: 0.5,
        created_at: 7,
    }
}

/// 层映射：l1 → L1 摘要；l2 与 graph → L2 事件（图谱保留标识前缀、正文按 L2 渲染）；未知层跳过。
#[test]
fn maps_recall_hits_with_graph_as_l2() {
    let l1 = MemoryUnit::from_recall_hit(&hit("l1", "L1:a", "摘要"), 120).expect("L1 应映射");
    assert_eq!(l1.kind, MemoryUnitKind::L1Summary);
    assert!(l1.text.starts_with("(L1) "));
    assert_eq!((l1.score, l1.created_at), (0.5, 7), "分数与时间沿用命中值");

    let l2 = MemoryUnit::from_recall_hit(&hit("l2", "L2:1", "事件"), 120).expect("L2 应映射");
    assert_eq!(l2.kind, MemoryUnitKind::L2Event);
    assert!(l2.text.starts_with("(L2) "));

    let graph = MemoryUnit::from_recall_hit(&hit("graph", "graph:Python", "Python"), 120)
        .expect("图谱命中应映射");
    assert_eq!(graph.kind, MemoryUnitKind::L2Event, "图谱实体归入 L2 事件");
    assert_eq!(graph.id, "graph:Python", "图谱标识前缀保留");
    assert!(graph.text.starts_with("(L2) "), "图谱正文按 L2 渲染");

    assert!(
        MemoryUnit::from_recall_hit(&hit("l3", "L3:x", "未知"), 120).is_none(),
        "未知层不进候选池"
    );
}

// =========================================================
// 整块取舍与预算边界
// =========================================================

/// 放不下的单元跳过并继续：后续更小单元仍可入选，入选正文不做块内截断。
#[test]
fn skips_oversized_units_and_keeps_smaller_ones_intact() {
    let big = "大".repeat(30);
    let units = vec![
        unit(MemoryUnitKind::L1Summary, "L1:big", &big, 1.0),
        unit(MemoryUnitKind::L1Summary, "L1:small1", "abcd", 0.5),
        unit(MemoryUnitKind::L1Summary, "L1:small2", "efgh", 0.4),
    ];

    let selection = select_memory_units(&units, 20);

    assert_eq!(selected_ids(&selection), vec!["L1:small1", "L1:small2"]);
    assert_eq!(selection.used_chars, 16, "计费字符含每条 4 字符渲染开销");
    assert!(
        selection.units.iter().all(|unit| unit.text.len() == 4),
        "入选单元正文保持原样"
    );
}

/// 预算为 0 返回空结果。
#[test]
fn zero_budget_selects_nothing() {
    let units = vec![unit(MemoryUnitKind::L1Summary, "L1:a", "abcd", 1.0)];

    let selection = select_memory_units(&units, 0);

    assert!(selection.units.is_empty());
    assert_eq!(selection.used_chars, 0);
}

/// 空正文单元不参与选择（摘要上限为 0 等边界）。
#[test]
fn empty_text_units_are_skipped() {
    let units = vec![
        unit(MemoryUnitKind::L1Summary, "L1:empty", "   ", 9.0),
        unit(MemoryUnitKind::L1Summary, "L1:real", "abcd", 0.1),
    ];

    let selection = select_memory_units(&units, 1000);

    assert_eq!(selected_ids(&selection), vec!["L1:real"]);
}

// =========================================================
// L1 原文片段
// =========================================================

/// 片段与 L1 摘要同组归一（共用 L1 分母）：同分同长度时按 L2 > L1 摘要 > 片段决胜。
#[test]
fn excerpt_ranks_with_recall_class() {
    let units = vec![
        unit(MemoryUnitKind::L1Excerpt, "L1:a#excerpt", "abcd", 1.0),
        unit(MemoryUnitKind::L1Summary, "L1:a", "abcd", 1.0),
        unit(MemoryUnitKind::L2Event, "L2:1", "abcd", 1.0),
    ];

    let selection = select_memory_units(&units, 1000);

    assert_eq!(
        selected_ids(&selection),
        vec!["L2:1", "L1:a", "L1:a#excerpt"]
    );
}

/// 片段与同源摘要标识不同：预算足够时两者同时入选，不被同标识去重吃掉。
#[test]
fn excerpt_and_summary_coexist_when_budget_allows() {
    let units = vec![
        unit(MemoryUnitKind::L1Summary, "L1:a", "摘要行", 1.0),
        unit(MemoryUnitKind::L1Excerpt, "L1:a#excerpt", "原文行", 1.0),
    ];

    let selection = select_memory_units(&units, 1000);

    assert_eq!(selection.units.len(), 2, "片段与摘要各自保留");
    assert_eq!(selected_ids(&selection), vec!["L1:a", "L1:a#excerpt"]);
}

/// 片段不参与召回类判定（`is_recall` 为假，`is_excerpt` 为真）。
#[test]
fn excerpt_kind_flags() {
    assert!(!MemoryUnitKind::L1Excerpt.is_recall());
    assert!(MemoryUnitKind::L1Excerpt.is_excerpt());
    assert!(!MemoryUnitKind::L1Summary.is_excerpt());
}

/// 带 L1 行时按 L1 专用格式渲染（时段 + 实体），无行时回退基础格式。
#[test]
fn from_recall_hit_with_l1_renders_period_and_entities() {
    let mut l1 = ramaria_core::types::MemoryL1::new(
        uuid::Uuid::new_v4(),
        "聊到加班".to_string(),
        Some("夜间".to_string()),
    );
    l1.context_json = Some(r#"{"entities":{"persons":["小林"]}}"#.to_string());

    let with_l1 =
        MemoryUnit::from_recall_hit_with_l1(&hit("l1", "L1:a", "聊到加班"), Some(&l1), 120)
            .expect("L1 应映射");
    assert_eq!(with_l1.kind, MemoryUnitKind::L1Summary);
    assert_eq!(
        with_l1.text,
        "(L1) 夜间 — 聊到加班。实体：小林 [score=0.50]"
    );

    let without_l1 =
        MemoryUnit::from_recall_hit(&hit("l1", "L1:a", "聊到加班"), 120).expect("L1 应映射");
    assert_eq!(without_l1.text, "(L1) 聊到加班 [score=0.50]");
}

// =========================================================
// L2 溯源片段（011）
// =========================================================

/// L2 片段与 L1 片段同属原文类：同分同长度时按 L2 事件 > L1 摘要 > L1 片段 > L2 片段决胜。
#[test]
fn l2_excerpt_flags_and_priority() {
    assert!(MemoryUnitKind::L2Excerpt.is_excerpt());
    assert!(!MemoryUnitKind::L2Excerpt.is_recall());

    let units = vec![
        unit(MemoryUnitKind::L2Excerpt, "L2:1#excerpt:l1", "abcd", 1.0),
        unit(MemoryUnitKind::L2Event, "L2:1", "abcd", 1.0),
        unit(MemoryUnitKind::L1Summary, "L1:a", "abcd", 1.0),
        unit(MemoryUnitKind::L1Excerpt, "L1:a#excerpt", "abcd", 1.0),
    ];
    let selection = select_memory_units(&units, 1000);
    assert_eq!(
        selected_ids(&selection),
        vec!["L2:1", "L1:a", "L1:a#excerpt", "L2:1#excerpt:l1"]
    );
}

/// L2 片段超预算时整块跳过，不截半。
#[test]
fn oversized_l2_excerpt_is_skipped_intact() {
    let big = "片".repeat(40);
    let units = vec![
        unit(MemoryUnitKind::L2Excerpt, "L2:1#excerpt:l1", &big, 1.0),
        unit(MemoryUnitKind::L1Summary, "L1:a", "abcd", 0.5),
    ];
    let selection = select_memory_units(&units, 16);
    assert_eq!(selected_ids(&selection), vec!["L1:a"]);
    assert!(
        selection.units.iter().all(|unit| unit.text != big),
        "超预算片段不应以任何截断形式入选"
    );
}
