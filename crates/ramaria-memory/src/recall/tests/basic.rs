//! crates/ramaria-memory/src/recall/tests/basic.rs - 基础召回与降级用例
//!
//! 设计特点:
//! - 由 `recall::tests::mod` 以 `mod basic;` 收纳，经 `use super::*` 取用共享夹具
//! - 用例名与断言与原单文件一致

use super::*;

/// 正常检索：命中 L1 → 上下文文本、覆盖集合、结构化条目齐备。
#[tokio::test]
async fn hit_assembles_context_and_hits() {
    let cfg = config();
    let storage = test_storage("hit").await;
    let retriever = seeded_retriever("用户最近工作压力很大", "persona-0001");

    let output = assemble_recall(RecallInput {
        retriever: &retriever,
        keyword_mirror: &RwLock::new(KeywordService::new()),
        storage: storage.as_ref(),
        embedding: None,
        query: "工作压力",
        persona_uid: Some("persona-0001"),
        persona_kind: Some(PersonaKind::Char),
        retrieval: &cfg.retrieval,
        decay: &cfg.decay,
        utt: &cfg.utt,
        gates: RecallGates {
            memory_rag: true,
            utt: false,
        },
        memory_layers: RecallMemoryLayers::default(),
        now_ms: 2_000,
        as_of_ms: None,
    })
    .await;

    let context = output.memory_context.expect("应组装记忆上下文");
    assert!(context.contains("工作压力"), "上下文应含摘要: {context}");
    assert_eq!(output.doc_labels.len(), 1, "覆盖集合应含命中 L1");
    assert_eq!(output.hits.len(), 1);
    assert_eq!(output.fused_count, 1);
    assert_eq!(output.filtered_count, 1);
}

/// 闸门全关：不检索、不生成向量，输出为空结构。
#[tokio::test]
async fn gates_closed_returns_empty() {
    let cfg = config();
    let storage = test_storage("gates").await;
    let retriever = seeded_retriever("用户最近工作压力很大", "persona-0001");

    let output = assemble_recall(RecallInput {
        retriever: &retriever,
        keyword_mirror: &RwLock::new(KeywordService::new()),
        storage: storage.as_ref(),
        embedding: None,
        query: "工作压力",
        persona_uid: Some("persona-0001"),
        persona_kind: Some(PersonaKind::Char),
        retrieval: &cfg.retrieval,
        decay: &cfg.decay,
        utt: &cfg.utt,
        gates: RecallGates {
            memory_rag: false,
            utt: false,
        },
        memory_layers: RecallMemoryLayers::default(),
        now_ms: 2_000,
        as_of_ms: None,
    })
    .await;

    assert!(output.memory_context.is_none());
    assert!(output.utt_context.is_none());
    assert!(output.hits.is_empty());
    assert_eq!(output.fused_count, 0);
}

/// 索引未加载（服务层懒加载槽为 None）：空召回且不报错。
#[tokio::test]
async fn unloaded_slot_returns_empty() {
    let cfg = config();
    let storage = test_storage("slot").await;
    let slot: RwLock<Option<Retriever>> = RwLock::new(None);

    let output = assemble_recall(RecallInput {
        retriever: &slot,
        keyword_mirror: &RwLock::new(KeywordService::new()),
        storage: storage.as_ref(),
        embedding: None,
        query: "工作压力",
        persona_uid: Some("persona-0001"),
        persona_kind: Some(PersonaKind::Char),
        retrieval: &cfg.retrieval,
        decay: &cfg.decay,
        utt: &cfg.utt,
        gates: RecallGates {
            memory_rag: true,
            utt: false,
        },
        memory_layers: RecallMemoryLayers::default(),
        now_ms: 2_000,
        as_of_ms: None,
    })
    .await;

    assert!(output.memory_context.is_none());
    assert_eq!(output.fused_count, 0);
}
/// 关键词镜像通道：镜像为空时静默跳过（不影响 BM25 命中）。
#[tokio::test]
async fn keyword_mirror_empty_degrades_silently() {
    let cfg = config();
    let storage = test_storage("mirror").await;
    let retriever = seeded_retriever("用户讨论Rust编程", "persona-0001");

    let output = assemble_recall(RecallInput {
        retriever: &retriever,
        keyword_mirror: &RwLock::new(KeywordService::new()),
        storage: storage.as_ref(),
        embedding: None,
        query: "Rust",
        persona_uid: Some("persona-0001"),
        persona_kind: Some(PersonaKind::Char),
        retrieval: &cfg.retrieval,
        decay: &cfg.decay,
        utt: &cfg.utt,
        gates: RecallGates {
            memory_rag: true,
            utt: false,
        },
        memory_layers: RecallMemoryLayers::default(),
        now_ms: 2_000,
        as_of_ms: None,
    })
    .await;

    assert!(output.memory_context.is_some(), "BM25 通道应命中");
    assert_eq!(output.channels.keyword, 0, "镜像为空时关键词通道命中数为 0");
}

/// 对照测试：同一输入经两种句柄（在线管线的 `RwLock<Retriever>` 与服务层的
/// `RwLock<Option<Retriever>>` 懒加载槽）产出完全一致 —— 召回同源的直接证据。
#[tokio::test]
async fn both_handles_produce_identical_output() {
    let cfg = config();
    let storage = test_storage("both").await;

    // 两份内容相同的索引（文档 id 不同，不参与文本/分数比对）
    let make_doc = || L1DocView {
        evidence_notes: Vec::new(),
        id: Uuid::new_v4(),
        summary: "用户最近工作压力很大".to_string(),
        keywords: Some("工作压力,加班".to_string()),
        persona_uid: Some("persona-0001".to_string()),
        created_at: 1_000,
        occurred_at: 1_000,
        salience: 0.8,
        last_accessed_at: None,
    };
    let mut plain_retriever = Retriever::new();
    plain_retriever.index_l1(&make_doc());
    let plain = RwLock::new(plain_retriever);

    let mut slot_retriever = Retriever::new();
    slot_retriever.index_l1(&make_doc());
    let slot: RwLock<Option<Retriever>> = RwLock::new(Some(slot_retriever));

    let out_plain = assemble_recall(RecallInput {
        retriever: &plain,
        keyword_mirror: &RwLock::new(KeywordService::new()),
        storage: storage.as_ref(),
        embedding: None,
        query: "工作压力",
        persona_uid: Some("persona-0001"),
        persona_kind: Some(PersonaKind::Char),
        retrieval: &cfg.retrieval,
        decay: &cfg.decay,
        utt: &cfg.utt,
        gates: RecallGates {
            memory_rag: true,
            utt: false,
        },
        memory_layers: RecallMemoryLayers::default(),
        now_ms: 2_000,
        as_of_ms: None,
    })
    .await;

    let out_slot = assemble_recall(RecallInput {
        retriever: &slot,
        keyword_mirror: &RwLock::new(KeywordService::new()),
        storage: storage.as_ref(),
        embedding: None,
        query: "工作压力",
        persona_uid: Some("persona-0001"),
        persona_kind: Some(PersonaKind::Char),
        retrieval: &cfg.retrieval,
        decay: &cfg.decay,
        utt: &cfg.utt,
        gates: RecallGates {
            memory_rag: true,
            utt: false,
        },
        memory_layers: RecallMemoryLayers::default(),
        now_ms: 2_000,
        as_of_ms: None,
    })
    .await;

    assert_eq!(
        out_plain.memory_context, out_slot.memory_context,
        "两种句柄的上下文文本必须一致"
    );
    assert_eq!(out_plain.channels, out_slot.channels);
    assert_eq!(out_plain.fused_count, out_slot.fused_count);
    assert_eq!(out_plain.filtered_count, out_slot.filtered_count);
    let texts = |out: &RecallOutput| -> Vec<(String, String)> {
        out.hits
            .iter()
            .map(|h| (h.layer.clone(), format!("{:.6}", h.score)))
            .collect()
    };
    assert_eq!(texts(&out_plain), texts(&out_slot));
}
