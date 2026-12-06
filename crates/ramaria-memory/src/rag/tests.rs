//! crates/ramaria-memory/src/rag/tests.rs - Ramaria Persona-Aware RAG 单元测试
//!
//! 设计特点:
//! - 位于 rag 模块内，经 use super::* 取用被测项（含 pub(crate) 函数）。
//! - 由 rag.rs 以 #[cfg(test)] mod tests; 收纳，与生产代码物理隔离。
//! - 覆盖配置映射、人格阈值过滤、分层配额与上下文格式化。
//! - 用例为确定性断言，可离线运行。

use super::*;
use crate::bm25::DocId;
use ramaria_core::types::EvidenceNote;

/// 默认 core 检索配置的 rag 格式化参数与 `RagConfig::default()` 一致；
/// `max_memories` 取 3.2 检索基线 20（显式非 0 值）。
#[test]
fn from_retrieval_config_default_equals_rag_default() {
    let mapped = RagConfig::from_retrieval_config(&RetrievalConfig::default());
    let base = RagConfig::default();
    assert_eq!(mapped.persona_aware, base.persona_aware);
    assert_eq!(mapped.share_threshold_user, base.share_threshold_user);
    assert_eq!(mapped.share_threshold_char, base.share_threshold_char);
    assert_eq!(mapped.share_threshold_rama, base.share_threshold_rama);
    assert_eq!(mapped.max_memories, 20, "3.2 检索基线默认 20");
    assert_eq!(mapped.max_summary_chars, base.max_summary_chars);
    assert_eq!(mapped.include_graph_entities, base.include_graph_entities);
}

/// `rag_max_memories = 0` 时取分层条数之和；分层也为 0 时回退 5。
#[test]
fn from_retrieval_config_auto_memories_follows_layer_quotas() {
    let core = RetrievalConfig {
        l1_retrieve_top_k: 12,
        l2_retrieve_top_k: 2,
        rag_max_memories: 0,
        ..Default::default()
    };
    assert_eq!(RagConfig::from_retrieval_config(&core).max_memories, 14);

    let core = RetrievalConfig {
        l1_retrieve_top_k: 1,
        l2_retrieve_top_k: 1,
        rag_max_memories: 0,
        ..Default::default()
    };
    assert_eq!(
        RagConfig::from_retrieval_config(&core).max_memories,
        4,
        "低于下限钳制到 4"
    );

    let core = RetrievalConfig {
        l1_retrieve_top_k: 0,
        l2_retrieve_top_k: 0,
        rag_max_memories: 0,
        ..Default::default()
    };
    assert_eq!(
        RagConfig::from_retrieval_config(&core).max_memories,
        5,
        "未经服务层估算的直接调用回退 5"
    );
}

/// 显式修改 core 的 `rag_*` 字段 → 组装后的 RagConfig 真实生效（独立于其它路）。
#[test]
fn from_retrieval_config_maps_rag_fields() {
    let core = RetrievalConfig {
        rag_max_memories: 2,
        rag_max_summary_chars: 40,
        rag_share_threshold_user: 0.9,
        rag_share_threshold_char: 0.8,
        rag_share_threshold_rama: 0.1,
        rag_include_graph_entities: false,
        ..Default::default()
    };

    let mapped = RagConfig::from_retrieval_config(&core);
    assert_eq!(mapped.max_memories, 2);
    assert_eq!(mapped.max_summary_chars, 40);
    assert_eq!(mapped.share_threshold_user, 0.9);
    assert_eq!(mapped.share_threshold_char, 0.8);
    assert_eq!(mapped.share_threshold_rama, 0.1);
    assert!(!mapped.include_graph_entities);
}

fn make_test_result(summary: &str, layer: &str, share: Option<f64>, score: f64) -> SearchResult {
    SearchResult {
        doc_id: if layer == "l1" {
            DocId::L1(uuid::Uuid::new_v4())
        } else {
            DocId::L2(1)
        },
        layer: layer.to_string(),
        rrf_score: score,
        bm25_score: Some(score),
        vector_score: None,
        graph_score: None,
        persona_uid: Some("user-0001".to_string()),
        share,
        created_at: 1000,
        last_accessed_at: None,
        doc_summary: summary.to_string(),
        salience: (layer == "l1").then_some(0.5),
    }
}

// ---- PersonaKind ----

#[test]
fn persona_kind_from_uid() {
    assert_eq!(PersonaKind::from_uid("rama-0001"), PersonaKind::Rama);
    assert_eq!(PersonaKind::from_uid("user-0001"), PersonaKind::User);
    assert_eq!(PersonaKind::from_uid("char-0003"), PersonaKind::Char);
    assert_eq!(PersonaKind::from_uid("oc-0001"), PersonaKind::Oc);
    assert_eq!(PersonaKind::from_uid("hist-0002"), PersonaKind::Hist);
    // 未知前缀保守回退为 Char
    assert_eq!(PersonaKind::from_uid("unknown-0001"), PersonaKind::Char);
}

#[test]
fn persona_min_share() {
    let config = RagConfig::default();
    // Rama 全量 by default (0.0)
    assert!(
        (PersonaKind::Rama.min_share(
            config.share_threshold_rama,
            config.share_threshold_user,
            config.share_threshold_char
        ) - 0.0)
            .abs()
            < f64::EPSILON
    );
    assert!(
        (PersonaKind::User.min_share(
            config.share_threshold_rama,
            config.share_threshold_user,
            config.share_threshold_char
        ) - 0.3)
            .abs()
            < f64::EPSILON
    );
    // Char/Anim/Oc/Hist all use char_threshold
    for kind in [
        PersonaKind::Char,
        PersonaKind::Anim,
        PersonaKind::Oc,
        PersonaKind::Hist,
    ] {
        assert!(
            (kind.min_share(
                config.share_threshold_rama,
                config.share_threshold_user,
                config.share_threshold_char
            ) - 0.5)
                .abs()
                < f64::EPSILON
        );
    }
}

// ---- filter_by_persona ----

#[test]
fn filter_rama_sees_all() {
    let config = RagConfig::default();
    let results = vec![
        make_test_result("私密内容", "l2", Some(0.1), 0.9),
        make_test_result("公开内容", "l2", Some(0.9), 0.8),
        make_test_result("L1无share", "l1", None, 0.7),
    ];
    let filtered = filter_by_persona(&results, PersonaKind::Rama, &config);
    assert_eq!(filtered.len(), 3);
}

#[test]
fn filter_user_hides_low_share() {
    let config = RagConfig::default();
    let results = vec![
        make_test_result("私密", "l2", Some(0.1), 0.9), // share=0.1 < 0.3 → 过滤
        make_test_result("公开", "l2", Some(0.5), 0.8), // share=0.5 ≥ 0.3 → 保留
        make_test_result("L1", "l1", None, 0.7),        // no share → 保留
    ];
    let filtered = filter_by_persona(&results, PersonaKind::User, &config);
    assert_eq!(filtered.len(), 2);
    assert!(!filtered.iter().any(|r| r.doc_summary == "私密"));
}

#[test]
fn filter_character_strict() {
    let config = RagConfig::default();
    let results = vec![
        make_test_result("私密", "l2", Some(0.3), 0.9), // 0.3 < 0.5 → 过滤
        make_test_result("公开", "l2", Some(0.7), 0.8), // 0.7 ≥ 0.5 → 保留
    ];
    let filtered = filter_by_persona(&results, PersonaKind::Char, &config);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].doc_summary, "公开");
}

#[test]
fn filter_disabled_persona_aware() {
    let config = RagConfig {
        persona_aware: false,
        ..Default::default()
    };

    let results = vec![make_test_result("超私密", "l2", Some(0.01), 0.9)];
    let filtered = filter_by_persona(&results, PersonaKind::Char, &config);
    assert_eq!(filtered.len(), 1);
}

#[test]
fn filter_share_threshold_boundary() {
    let config = RagConfig::default();
    // share = 0.3 刚好在 user 阈值上
    let results = vec![make_test_result("边界", "l2", Some(0.3), 0.9)];
    let filtered = filter_by_persona(&results, PersonaKind::User, &config);
    assert_eq!(filtered.len(), 1);
}

// ---- format_context_text ----

#[test]
fn format_context_produces_structured_output() {
    let config = RagConfig::default();
    let r1 = make_test_result("今天学习了Rust", "l1", None, 0.9);
    let r2 = make_test_result("完成Rust项目", "l2", Some(0.8), 0.85);
    let results = vec![&r1, &r2];
    let text = format_context_text(&results, &config);
    assert!(text.contains("[相关记忆]"));
    assert!(text.contains("(L1)"));
    assert!(text.contains("(L2)"));
    assert!(text.contains("今天学习了Rust"));
    assert!(text.contains("完成Rust项目"));
}

#[test]
fn format_context_empty() {
    let config = RagConfig::default();
    let empty: Vec<&SearchResult> = vec![];
    let text = format_context_text(&empty, &config);
    assert!(text.contains("（无）"));
}

#[test]
fn format_context_max_memories() {
    let config = RagConfig {
        max_memories: 2,
        ..Default::default()
    };

    let results: Vec<SearchResult> = (0..5)
        .map(|i| make_test_result(&format!("文档{}", i), "l1", None, 1.0 - i as f64 * 0.1))
        .collect();
    let refs: Vec<&SearchResult> = results.iter().collect();
    let text = format_context_text(&refs, &config);

    // 应有 2 条文档
    assert!(text.contains("1. "));
    assert!(text.contains("2. "));
    assert!(!text.contains("3. "));
}

#[test]
fn format_context_long_summary_truncation() {
    let config = RagConfig {
        max_summary_chars: 10,
        ..Default::default()
    };

    let long = "这是一段非常长的描述文本需要被截断";
    let r = make_test_result(long, "l1", None, 0.9);
    let results = vec![&r];
    let text = format_context_text(&results, &config);

    // 截断后后应有省略号
    assert!(text.contains('…'));
}

// ---- apply_layer_quotas ----

/// 分层配额按层截断并保持分数顺序；图谱条目不占层配额、不被剔除。
#[test]
fn layer_quotas_truncate_per_layer_and_keep_graph() {
    let results = [
        make_test_result("L1-高分", "l1", None, 0.95),
        make_test_result("L2-高分", "l2", Some(0.9), 0.90),
        make_test_result("L1-次分", "l1", None, 0.85),
        make_test_result("图谱", "graph", None, 0.80),
        make_test_result("L1-超配额", "l1", None, 0.75),
        make_test_result("L2-超配额", "l2", Some(0.9), 0.70),
    ];
    let filtered: Vec<&SearchResult> = results.iter().collect();

    let (kept, dropped) = apply_layer_quotas(filtered, 2, 1);
    let summaries: Vec<&str> = kept.iter().map(|r| r.doc_summary.as_str()).collect();
    assert_eq!(
        summaries,
        vec!["L1-高分", "L2-高分", "L1-次分", "图谱"],
        "按输入顺序保留 2 条 L1 + 1 条 L2，图谱放行"
    );
    assert_eq!(dropped.len(), 2, "超配额条目登记为丢弃");
    assert_eq!(dropped[0].0, results[4].doc_id.to_string());
    assert_eq!(dropped[1].0, results[5].doc_id.to_string());
}

// ---- format_l1_memory_unit_text ----

/// 时段 + 摘要 + 氛围 + 三类实体依次拼接，分数后缀保留两位小数。
#[test]
fn l1_line_includes_period_atmosphere_and_entities() {
    let context =
        r#"{"entities":{"persons":["小林","阿杰"],"works":["流浪地球"],"numbers":["42"]}}"#;
    let text = format_l1_memory_unit_text(
        Some("夜间"),
        "聊到加班到很晚",
        Some("疲惫"),
        Some(context),
        0.87,
        120,
    );

    assert_eq!(
        text,
        "(L1) 夜间 — 聊到加班到很晚。氛围：疲惫。实体：小林、阿杰、流浪地球、42 [score=0.87]"
    );
}

/// 仅实体：无时段无氛围时保持 `(L1) 摘要` 基础形态并追加实体段。
#[test]
fn l1_line_with_entities_only() {
    let context = r#"{"entities":{"persons":["小林"]}}"#;
    let text = format_l1_memory_unit_text(None, "聊到搬家", None, Some(context), 0.5, 120);

    assert_eq!(text, "(L1) 聊到搬家。实体：小林 [score=0.50]");
}

/// 无实体（缺字段 / 空数组 / 非法 JSON）回退基础格式，与旧渲染一致。
#[test]
fn l1_line_without_entities_falls_back() {
    for context in [
        None,
        Some(""),
        Some("{\"chat_partners\":[\"user-0001\"]}"),
        Some("{\"entities\":{\"persons\":[]}}"),
        Some("not json"),
    ] {
        let text = format_l1_memory_unit_text(Some("上午"), "聊了旅行", None, context, 0.25, 120);
        assert_eq!(text, "(L1) 上午 — 聊了旅行 [score=0.25]");
    }
}

/// 实体去重且跳过空白项，三类按 persons → works → numbers 顺序拼接。
#[test]
fn l1_entities_dedup_and_order() {
    let context =
        r#"{"entities":{"numbers":["7","7"],"persons":[" ","小林"],"works":["三体","小林"]}}"#;
    let text = format_l1_memory_unit_text(None, "聊书", None, Some(context), 0.4, 120);

    assert_eq!(text, "(L1) 聊书。实体：小林、三体、7 [score=0.40]");
}

/// 超限先丢氛围；仍超限截摘要，且总长不超过上限。
#[test]
fn l1_line_drops_atmosphere_then_truncates_summary() {
    let summary = "聊".repeat(120);
    let atmosphere = "气氛描述".repeat(10);
    let context = r#"{"entities":{"persons":["小林"]}}"#;

    // 第一步：丢氛围后放得下 → 氛围消失、摘要完整
    let full_len = format_l1_memory_unit_text(
        Some("夜间"),
        &summary,
        Some(&atmosphere),
        Some(context),
        0.9,
        1000,
    )
    .chars()
    .count();
    assert!(full_len > 120);

    let text = format_l1_memory_unit_text(
        Some("夜间"),
        &summary,
        Some(&atmosphere),
        Some(context),
        0.9,
        120,
    );
    assert!(!text.contains("氛围："), "超限先丢氛围: {text}");
    assert!(text.chars().count() <= 120, "总长不超过上限");
    assert!(text.contains("。实体：小林"), "实体保留");
    assert!(text.ends_with("[score=0.90]"), "分数保留: {text}");
    assert!(text.contains('…'), "摘要被截断");
}

/// 超长实体挤压摘要空间时先截实体并加省略号。
#[test]
fn l1_line_shrinks_entities_when_they_crowd_out_summary() {
    let entities = "名".repeat(200);
    let context = format!(r#"{{"entities":{{"persons":["{entities}"]}}}}"#);
    let text = format_l1_memory_unit_text(None, "聊到近况", None, Some(&context), 0.3, 120);

    assert!(text.chars().count() <= 120, "总长不超过上限: {text}");
    assert!(text.contains("。实体："), "实体段保留（被截短）: {text}");
    assert!(text.ends_with("[score=0.30]"), "分数保留: {text}");
}

/// 上限为 0 时不产出正文。
#[test]
fn l1_line_zero_budget_is_empty() {
    assert_eq!(
        format_l1_memory_unit_text(Some("夜间"), "摘要", None, None, 0.5, 0),
        ""
    );
}

// =========================================================
// 证据载荷（010）
// =========================================================

fn note(text: &str, who: Option<&str>, time: Option<&str>) -> EvidenceNote {
    EvidenceNote::with_slots(
        text,
        time.map(str::to_string),
        who.map(str::to_string),
        None,
    )
}

/// 摘要行之后追加证据段：最多 2 条，以 `；证据：` 起段。
#[test]
fn l1_line_appends_evidence_after_summary() {
    let notes = vec![
        note("每周三晚上都去球场", Some("小林"), Some("上周")),
        note("最近迷上了潜水", None, None),
    ];
    let text =
        format_l1_memory_unit_text_with_evidence(None, "聊到运动", None, None, &notes, 0.5, 120);

    assert!(text.starts_with("(L1) 聊到运动 [score=0.50]；证据："));
    assert!(text.contains("每周三晚上都去球场"));
    assert!(text.contains("；最近迷上了潜水"));
}

/// 无证据时与旧格式逐字一致。
#[test]
fn l1_line_without_evidence_matches_legacy() {
    let legacy = format_l1_memory_unit_text(Some("夜间"), "聊到加班", None, None, 0.5, 120);
    let with_empty = format_l1_memory_unit_text_with_evidence(
        Some("夜间"),
        "聊到加班",
        None,
        None,
        &[],
        0.5,
        120,
    );
    assert_eq!(with_empty, legacy);
}

/// 证据按条独立裁剪：每条不超过 60 字、最多 2 条、空证据跳过，摘要行不受影响。
#[test]
fn evidence_notes_are_clipped_per_note() {
    let long = "证".repeat(100);
    let notes = vec![
        note(&long, None, None),
        note("   ", None, None),
        note("第二条证据", None, None),
        note("第三条不应出现", None, None),
    ];
    let text = format_l1_memory_unit_text_with_evidence(
        None,
        "摘要不受影响",
        None,
        None,
        &notes,
        0.4,
        120,
    );

    assert!(text.starts_with("(L1) 摘要不受影响 [score=0.40]；证据："));
    assert!(!text.contains(&long), "超长证据应被截断");
    assert!(text.contains('…'), "截断应带省略号");
    assert!(text.contains("；第二条证据"));
    assert!(!text.contains("第三条不应出现"), "最多只追加 2 条证据");
}
