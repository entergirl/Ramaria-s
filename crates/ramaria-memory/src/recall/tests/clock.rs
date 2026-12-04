//! crates/ramaria-memory/src/recall/tests/clock.rs - 查询时钟与未来过滤用例
//!
//! 设计特点:
//! - 由 `recall::tests::mod` 以 `mod clock;` 收纳，经 `use super::*` 取用共享夹具
//! - 用例名与断言与原单文件一致

use super::*;

// =========================================================
// 查询时钟（as_of）
// =========================================================

/// 一天毫秒数（查询时钟用例的时间刻度）。
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// 未来过滤：事件结束时间晚于查询时钟时，该事件在融合前被剔除并记入轨迹。
#[tokio::test]
async fn future_units_dropped_before_fusion() {
    let cfg = config();
    let storage = test_storage("as-of-future").await;
    let retriever = RwLock::new(Retriever::new());
    let l1_id = Uuid::new_v4();
    {
        let mut guard = retriever.write().expect("锁可用");
        guard.index_l1(&L1DocView {
            evidence_notes: Vec::new(),
            id: l1_id,
            summary: "用户最近工作压力很大（历史摘要）".to_string(),
            keywords: Some("工作压力".to_string()),
            persona_uid: Some("char-0001".to_string()),
            created_at: 2_000,
            occurred_at: 2_000,
            salience: 0.8,
            last_accessed_at: None,
        });
        // 事件开始早于时钟、结束晚于时钟：只有按结束时间判定才会被剔除。
        guard.index_l2(&L2DocView {
            id: 9,
            title: "工作压力事件".to_string(),
            summary: "用户后来又一次提到工作压力".to_string(),
            keywords: Some("工作压力".to_string()),
            attitude: None,
            paraphrase: None,
            persona_uid: "char-0001".to_string(),
            share: 1.0,
            confidence: 0.9,
            created_at: 2_500,
            start: 2_500,
            end: 9_000,
            salience: 0.8,
        });
    }

    let mut trace = RecallTrace::default();
    let output = assemble_recall_with(
        RecallInput {
            retriever: &retriever,
            keyword_mirror: &RwLock::new(KeywordService::new()),
            storage: storage.as_ref(),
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
            memory_layers: RecallMemoryLayers::default(),
            now_ms: 10_000,
            as_of_ms: Some(5_000),
        },
        RecallOptions {
            trace: Some(&mut trace),
            touch: true,
            ..RecallOptions::default()
        },
    )
    .await;

    assert_eq!(
        output.hits.len(),
        1,
        "只有历史摘要应命中: {:?}",
        output.hits
    );
    assert_eq!(output.hits[0].id, format!("L1:{l1_id}"));
    let context = output.memory_context.unwrap_or_default();
    assert!(
        context.contains("历史摘要"),
        "上下文应含历史摘要: {context}"
    );
    assert!(
        !context.contains("后来"),
        "未来事件不应进入上下文: {context}"
    );

    let future = trace
        .retrieval
        .dropped
        .iter()
        .find(|d| d.reason == DropReason::Future)
        .expect("应记录未来剔除");
    assert_eq!(future.id, "L2:9");
    assert!(future.score > 0.0, "分数应取该 label 的通道原始分");
}

/// 查询时钟即衰减基准：同一记忆在两个时钟节点上的衰减后分数不同，节点越晚分数越低。
#[tokio::test]
async fn query_clock_sets_decay_benchmark() {
    let cfg = config();
    let storage = test_storage("as-of-decay").await;
    let retriever = seeded_retriever("用户最近工作压力很大", "persona-0001");
    // 当前时间固定：若衰减误用 now_ms，两个时钟节点的分数会完全相同。
    let fixed_now = 1_000 + 10 * DAY_MS;

    let run = |as_of: i64| {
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
                now_ms: fixed_now,
                as_of_ms: Some(as_of),
            })
            .await
        }
    };

    let early = run(1_000 + 10 * DAY_MS).await;
    let late = run(1_000 + 40 * DAY_MS).await;
    let score = |output: &RecallOutput| {
        output
            .hits
            .first()
            .expect("同一记忆在前后两个时钟都应命中")
            .score
    };
    assert!(
        score(&late) < score(&early),
        "更晚的查询时钟应得到更低的衰减后分数: early={}, late={}",
        score(&early),
        score(&late)
    );
}

/// 通道命中计数映射：四个通道都出现在 `as_map` 输出中（含 0 值）。
#[test]
fn channels_map_contains_all_channels() {
    let map = RecallChannels {
        vector: 2,
        bm25: 3,
        keyword: 1,
        graph: 0,
    }
    .as_map();
    assert_eq!(map.get("vector"), Some(&2));
    assert_eq!(map.get("bm25"), Some(&3));
    assert_eq!(map.get("keyword"), Some(&1));
    assert_eq!(map.get("graph"), Some(&0));
}
