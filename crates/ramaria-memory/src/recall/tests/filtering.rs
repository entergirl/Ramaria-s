//! crates/ramaria-memory/src/recall/tests/filtering.rs - 人格过滤与记忆子层用例
//!
//! 设计特点:
//! - 由 `recall::tests::mod` 以 `mod filtering;` 收纳，经 `use super::*` 取用共享夹具
//! - 用例名与断言与原单文件一致

use super::*;

/// Persona-Aware 过滤：低 share 的 L2 事件对角色类 persona 不可见。
#[tokio::test]
async fn persona_filter_hides_low_share_event() {
    let cfg = config();
    let storage = test_storage("filter").await;
    let retriever = RwLock::new(Retriever::new());
    {
        let mut guard = retriever.write().expect("锁可用");
        guard.index_l2(&L2DocView {
            id: 42,
            title: "低分享事件".to_string(),
            summary: "用户提到秘密".to_string(),
            keywords: Some("秘密".to_string()),
            attitude: None,
            paraphrase: None,
            persona_uid: "char-0001".to_string(),
            share: 0.1,
            confidence: 0.9,
            created_at: 1_000,
            start: 1_000,
            end: 1_000,
            salience: 0.8,
        });
    }

    let output = assemble_recall(RecallInput {
        retriever: &retriever,
        keyword_mirror: &RwLock::new(KeywordService::new()),
        storage: storage.as_ref(),
        embedding: None,
        query: "秘密",
        persona_uid: Some("char-0001"),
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

    assert_eq!(output.fused_count, 1, "融合层应命中事件");
    assert_eq!(output.filtered_count, 0, "share 低于角色阈值应被过滤");
    assert!(output.memory_context.is_none());
}

/// 记忆子层开关：只请求 L1 时不返回 L2（反向亦然），段落文本同步收窄。
#[tokio::test]
async fn memory_layer_switch_filters_sublayers() {
    let cfg = config();
    let storage = test_storage("layers").await;
    let retriever = RwLock::new(Retriever::new());
    {
        let mut guard = retriever.write().expect("锁可用");
        guard.index_l1(&L1DocView {
            evidence_notes: Vec::new(),
            id: Uuid::new_v4(),
            summary: "用户最近工作压力很大（摘要侧）".to_string(),
            keywords: Some("工作压力".to_string()),
            persona_uid: Some("char-0001".to_string()),
            created_at: 1_000,
            occurred_at: 1_000,
            salience: 0.8,
            last_accessed_at: None,
        });
        guard.index_l2(&L2DocView {
            id: 7,
            title: "工作压力事件".to_string(),
            summary: "用户在群聊里被点名批评（事件侧）".to_string(),
            keywords: Some("工作压力".to_string()),
            attitude: None,
            paraphrase: None,
            persona_uid: "char-0001".to_string(),
            share: 1.0,
            confidence: 0.9,
            created_at: 1_000,
            start: 1_000,
            end: 1_000,
            salience: 0.8,
        });
    }

    let run = |layers: RecallMemoryLayers| {
        let retriever = &retriever;
        let storage = storage.as_ref();
        let cfg = &cfg;
        async move {
            assemble_recall(RecallInput {
                retriever,
                keyword_mirror: &RwLock::new(KeywordService::new()),
                storage,
                embedding: None,
                query: "工作压力",
                persona_uid: Some("char-0001"),
                persona_kind: Some(PersonaKind::Char),
                retrieval: &cfg.retrieval,
                decay: &cfg.decay,
                utt: &cfg.utt,
                gates: RecallGates {
                    memory_rag: true,
                    utt: false,
                },
                memory_layers: layers,
                now_ms: 2_000,
                as_of_ms: None,
            })
            .await
        }
    };

    // 先确认两层都能被命中（否则下面的断言没有意义）
    let both = run(RecallMemoryLayers::both()).await;
    assert!(
        both.hits.iter().any(|h| h.layer == "l1") && both.hits.iter().any(|h| h.layer == "l2"),
        "两层应都能命中: {:?}",
        both.hits
    );

    // 只要 L1：无 L2 条目、段落不含事件侧文本
    let l1_only = run(RecallMemoryLayers::l1_only()).await;
    assert!(
        l1_only.hits.iter().all(|h| h.layer == "l1"),
        "不应含 L2 条目"
    );
    let context = l1_only.memory_context.unwrap_or_default();
    assert!(context.contains("摘要侧"), "应含 L1 文本: {context}");
    assert!(!context.contains("事件侧"), "不应含 L2 文本: {context}");

    // 只要 L2：无 L1 条目、段落不含摘要侧文本
    let l2_only = run(RecallMemoryLayers::l2_only()).await;
    assert!(
        l2_only.hits.iter().all(|h| h.layer == "l2"),
        "不应含 L1 条目"
    );
    let context = l2_only.memory_context.unwrap_or_default();
    assert!(context.contains("事件侧"), "应含 L2 文本: {context}");
    assert!(!context.contains("摘要侧"), "不应含 L1 文本: {context}");

    // 开关判定：图谱实体来源为 L2 事件，跟随 l2 开关（仅 L1 时不参与）
    assert!(RecallMemoryLayers::l2_only().allows("graph"));
    assert!(!RecallMemoryLayers::l1_only().allows("graph"));
    assert!(RecallMemoryLayers::l1_only().any());
    assert!(!RecallMemoryLayers::l2_only().allows("l1"));
}
