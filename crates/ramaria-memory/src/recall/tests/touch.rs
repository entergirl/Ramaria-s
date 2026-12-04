//! crates/ramaria-memory/src/recall/tests/touch.rs - 访问时间刷新用例
//!
//! 设计特点:
//! - 由 `recall::tests::mod` 以 `mod touch;` 收纳，经 `use super::*` 取用共享夹具
//! - 用例名与断言与原单文件一致

use super::*;

// =========================================================
// 访问时间刷新开关（touch）
// =========================================================

/// 造一个 persona 行（L1 外键依赖）。
async fn seed_persona_row(storage: &dyn StorageBackend, persona_uid: &str) {
    let persona = Persona::new(
        persona_uid.to_string(),
        "测试人格".to_string(),
        PersonaKind::Char,
        1,
        "local".to_string(),
    );
    storage
        .create_persona(&persona)
        .await
        .expect("插入 persona 应成功");
}

/// 读取 L1 行的访问时间（None = 从未被访问）。
async fn l1_access_time(storage: &dyn StorageBackend, id: Uuid) -> Option<i64> {
    storage
        .get_memory_l1(id)
        .await
        .expect("读取 L1 应成功")
        .expect("L1 行应存在")
        .last_accessed_at
}

/// touch=false：不写访问时间，且召回输出与 touch=true 逐字段相等。
#[tokio::test]
async fn touch_disabled_skips_access_time_write() {
    let cfg = config();
    let storage = test_storage("touch-switch").await;
    seed_persona_row(storage.as_ref(), "persona-0001").await;

    let session = storage
        .create_session(Some("persona-0001"))
        .await
        .expect("创建会话应成功");
    let mut l1 = MemoryL1::new(session.id, "用户最近工作压力很大".to_string(), None);
    l1.persona_uid = Some("persona-0001".to_string());
    l1.created_at = 1_000;
    let l1_id = l1.id;
    storage.save_memory_l1(&l1).await.expect("写入 L1 应成功");

    let retriever = RwLock::new({
        let mut retriever = Retriever::new();
        retriever.index_l1(&L1DocView {
            evidence_notes: Vec::new(),
            id: l1_id,
            summary: "用户最近工作压力很大".to_string(),
            keywords: Some("工作压力".to_string()),
            persona_uid: Some("persona-0001".to_string()),
            created_at: 1_000,
            occurred_at: 1_000,
            salience: 0.8,
            last_accessed_at: None,
        });
        retriever
    });

    let run = |touch: bool| {
        let retriever = &retriever;
        let storage = storage.as_ref();
        let cfg = &cfg;
        async move {
            assemble_recall_with(
                RecallInput {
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
                    now_ms: 2_000,
                    as_of_ms: None,
                },
                RecallOptions {
                    trace: None,
                    touch,
                    ..RecallOptions::default()
                },
            )
            .await
        }
    };

    assert_eq!(
        l1_access_time(storage.as_ref(), l1_id).await,
        None,
        "新建 L1 不应有访问时间"
    );

    let untouched = run(false).await;
    assert_eq!(
        l1_access_time(storage.as_ref(), l1_id).await,
        None,
        "touch=false 不应刷新访问时间"
    );

    let touched = run(true).await;
    assert_eq!(
        l1_access_time(storage.as_ref(), l1_id).await,
        Some(2_000),
        "touch=true 应按查询时钟写入访问时间"
    );

    assert_eq!(untouched.memory_context, touched.memory_context);
    assert_eq!(untouched.doc_labels, touched.doc_labels);
    assert_eq!(untouched.utt_context, touched.utt_context);
    assert_eq!(untouched.hits, touched.hits);
    assert_eq!(untouched.channels, touched.channels);
    assert_eq!(untouched.fused_count, touched.fused_count);
    assert_eq!(untouched.filtered_count, touched.filtered_count);
}
