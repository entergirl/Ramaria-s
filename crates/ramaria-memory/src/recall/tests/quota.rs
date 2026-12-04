//! crates/ramaria-memory/src/recall/tests/quota.rs - 分层配额与层内归一用例
//!
//! 设计特点:
//! - 由 `recall::tests::mod` 以 `mod quota;` 收纳，经 `use super::*` 取用共享夹具
//! - 用例名与断言与原单文件一致

use super::*;

/// 分层配额：L1 超配额按分数截断，L2 候选不被 L1 挤占，丢弃记 `LayerQuota`。
#[tokio::test]
async fn layer_quotas_truncate_l1_and_keep_l2() {
    let mut cfg = config();
    // 融合候选取 l1 + l2 = 4；L2 短文本排在首位，其余 3 条 L1 进入候选
    cfg.retrieval.l1_retrieve_top_k = 2;
    cfg.retrieval.l2_retrieve_top_k = 2;
    let storage = test_storage("layer-quota").await;
    let retriever = RwLock::new(Retriever::new());
    {
        let mut guard = retriever.write().expect("锁可用");
        for summary in [
            "最近工作压力很大，晚上常常睡不好",
            "工作压力主要来自项目排期太紧",
            "工作压力大时喜欢一个人散步",
            "工作压力缓解之后想出去旅行",
        ] {
            guard.index_l1(&L1DocView {
                evidence_notes: Vec::new(),
                id: Uuid::new_v4(),
                summary: summary.to_string(),
                keywords: Some("工作压力".to_string()),
                persona_uid: Some("char-0001".to_string()),
                created_at: 1_000,
                occurred_at: 1_000,
                salience: 0.8,
                last_accessed_at: None,
            });
        }
        guard.index_l2(&L2DocView {
            id: 7,
            title: "工作压力".to_string(),
            summary: "工作压力".to_string(),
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
            now_ms: 2_000,
            as_of_ms: None,
        },
        RecallOptions {
            trace: Some(&mut trace),
            touch: false,
            ..RecallOptions::default()
        },
    )
    .await;

    let l1_hits = output.hits.iter().filter(|hit| hit.layer == "l1").count();
    let l2_hits = output.hits.iter().filter(|hit| hit.layer == "l2").count();
    assert_eq!(l1_hits, 2, "L1 按配额截断: {:?}", output.hits);
    assert_eq!(l2_hits, 1, "L2 候选不被 L1 挤占: {:?}", output.hits);
    // 层内归一后跨层绝对分不再单调；层内仍按衰减后分降序。
    for layer in ["l1", "l2"] {
        let scores: Vec<f64> = output
            .hits
            .iter()
            .filter(|hit| hit.layer == layer)
            .map(|hit| hit.score)
            .collect();
        assert!(
            scores.windows(2).all(|w| w[0] >= w[1]),
            "{layer} 层内保持分数降序: {scores:?}"
        );
    }
    assert_eq!(
        output.filtered_count,
        output.hits.len(),
        "过滤计数按配额后条数"
    );
    assert!(
        trace
            .dropped
            .iter()
            .any(|d| d.reason == DropReason::LayerQuota),
        "超配额条目记 LayerQuota"
    );
}

// =========================================================
// 层内归一（015）
// =========================================================

/// 构造排序用检索结果（只关心层与衰减后分）。
fn ranked_result(layer: &str, label: &str, score: f64) -> SearchResult {
    let doc_id = if layer == "l1" {
        DocId::L1(Uuid::new_v4())
    } else {
        DocId::L2(label.len() as i64)
    };
    SearchResult {
        doc_id,
        layer: layer.to_string(),
        rrf_score: score,
        bm25_score: None,
        vector_score: None,
        graph_score: None,
        persona_uid: Some("persona-0001".to_string()),
        share: None,
        created_at: 1_000,
        last_accessed_at: None,
        doc_summary: String::new(),
        salience: (layer == "l1").then_some(0.5),
    }
}

/// 归因指标：层内归一让 hits 窗口内的 L1 条数上升。
///
/// 旧：纯衰减分排序时 L2（10/9/8）挤满前 3，L1（3/2/1）为 0；
/// 新：L1 除以本层最大值后最高项为 1.0，与 L2 最高项并列，稳定排序保留 L1 在前 → L1 = 1。
#[test]
fn layer_normalization_can_raise_l1_hits() {
    let mut results = vec![
        ranked_result("l1", "l1-a", 3.0),
        ranked_result("l1", "l1-b", 2.0),
        ranked_result("l1", "l1-c", 1.0),
        ranked_result("l2", "l2-a", 10.0),
        ranked_result("l2", "l2-b", 9.0),
        ranked_result("l2", "l2-c", 8.0),
    ];

    let mut plain = results.clone();
    plain.sort_by(|a, b| {
        b.rrf_score
            .partial_cmp(&a.rrf_score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let l1_before = plain.iter().take(3).filter(|r| r.layer == "l1").count();

    sort_results_by_layer_normalized(&mut results);
    let l1_after = results.iter().take(3).filter(|r| r.layer == "l1").count();

    assert_eq!(l1_before, 0, "纯衰减分序下前 3 无 L1");
    assert!(l1_after > l1_before, "层内归一后 L1 条数应可能上升");
}
