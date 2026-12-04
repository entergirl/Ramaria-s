//! crates/ramaria-memory/src/recall/tests/persona.rs - utt 白名单与人格类型阈值用例
//!
//! 设计特点:
//! - 由 `recall::tests::mod` 以 `mod persona;` 收纳，经 `use super::*` 取用共享夹具
//! - 用例名与断言与原单文件一致

use super::*;

/// utt 原文通道：白名单内 persona + 闸门开启 → 渲染原文片段；白名单外不注入。
#[tokio::test]
async fn utt_respects_persona_whitelist() {
    let cfg = config();
    let storage = test_storage("utt").await;
    let retriever = RwLock::new(Retriever::new());
    {
        let mut guard = retriever.write().expect("锁可用");
        guard.index_utt(
            &UttDocView {
                id: 1,
                persona_uid: "char-0001".to_string(),
                session_id: Uuid::new_v4(),
                block_text: "今天天气真好我们一起去公园".to_string(),
                msg_count: 2,
                created_at: 1_000,
            },
            None,
        );
    }

    // 白名单内（char-0001）→ 注入
    let output = assemble_recall(RecallInput {
        retriever: &retriever,
        keyword_mirror: &RwLock::new(KeywordService::new()),
        storage: storage.as_ref(),
        embedding: None,
        query: "公园",
        persona_uid: Some("char-0001"),
        persona_kind: Some(PersonaKind::Char),
        retrieval: &cfg.retrieval,
        decay: &cfg.decay,
        utt: &cfg.utt,
        gates: RecallGates {
            memory_rag: false,
            utt: true,
        },
        memory_layers: RecallMemoryLayers::default(),
        now_ms: 2_000,
        as_of_ms: None,
    })
    .await;
    assert!(output.utt_context.is_some(), "白名单内应注入原文片段");

    // 白名单外（rama-0001）→ 不注入
    let output = assemble_recall(RecallInput {
        retriever: &retriever,
        keyword_mirror: &RwLock::new(KeywordService::new()),
        storage: storage.as_ref(),
        embedding: None,
        query: "公园",
        persona_uid: Some("rama-0001"),
        persona_kind: Some(PersonaKind::Rama),
        retrieval: &cfg.retrieval,
        decay: &cfg.decay,
        utt: &cfg.utt,
        gates: RecallGates {
            memory_rag: false,
            utt: true,
        },
        memory_layers: RecallMemoryLayers::default(),
        now_ms: 2_000,
        as_of_ms: None,
    })
    .await;
    assert!(output.utt_context.is_none(), "白名单外不注入原文");
}

/// 显式载体（uid 与 kind 背离）：utt 白名单按 `persona_kind` 判定，不看 uid 前缀。
#[tokio::test]
async fn utt_whitelist_follows_persona_kind_not_uid_prefix() {
    let cfg = config();
    let storage = test_storage("utt-drift").await;
    let retriever = RwLock::new(Retriever::new());
    let make_utt = |id: i64, persona_uid: &str| UttDocView {
        id,
        persona_uid: persona_uid.to_string(),
        session_id: Uuid::new_v4(),
        block_text: "今天天气真好我们一起去公园".to_string(),
        msg_count: 2,
        created_at: 1_000,
    };
    {
        let mut guard = retriever.write().expect("锁可用");
        guard.index_utt(&make_utt(1, "user-9999"), None);
        guard.index_utt(&make_utt(2, "char-9999"), None);
    }

    let run = |persona_uid: &'static str, kind: PersonaKind| {
        let retriever = &retriever;
        let storage = storage.as_ref();
        let cfg = &cfg;
        async move {
            assemble_recall(RecallInput {
                retriever,
                keyword_mirror: &RwLock::new(KeywordService::new()),
                storage,
                embedding: None,
                query: "公园",
                persona_uid: Some(persona_uid),
                persona_kind: Some(kind),
                retrieval: &cfg.retrieval,
                decay: &cfg.decay,
                utt: &cfg.utt,
                gates: RecallGates {
                    memory_rag: false,
                    utt: true,
                },
                memory_layers: RecallMemoryLayers::default(),
                now_ms: 2_000,
                as_of_ms: None,
            })
            .await
        }
    };

    // uid 前缀形似 user，但类型为角色类 → 放行（旧前缀推导会拒绝）
    let out = run("user-9999", PersonaKind::Char).await;
    assert!(
        out.utt_context.is_some(),
        "类型为角色类应放行原文注入（不按 uid 前缀拒绝）"
    );

    // uid 前缀形似 char，但类型为 user 类 → 拒绝（旧前缀推导会放行）
    let out = run("char-9999", PersonaKind::User).await;
    assert!(
        out.utt_context.is_none(),
        "类型为 user 类应拒绝原文注入（不按 uid 前缀放行）"
    );
}

/// Persona-Aware 阈值按显式类型：share=0.4 对 User 保留、对 Char 过滤、未知（None）按最严。
#[tokio::test]
async fn rag_threshold_follows_persona_kind() {
    let cfg = config();
    let storage = test_storage("kind-threshold").await;
    let retriever = RwLock::new(Retriever::new());
    {
        let mut guard = retriever.write().expect("锁可用");
        guard.index_l2(&L2DocView {
            id: 7,
            title: "边界分享事件".to_string(),
            summary: "用户提到边界内容".to_string(),
            keywords: Some("边界".to_string()),
            attitude: None,
            paraphrase: None,
            persona_uid: "char-0001".to_string(),
            share: 0.4,
            confidence: 0.9,
            created_at: 1_000,
            start: 1_000,
            end: 1_000,
            salience: 0.8,
        });
    }

    let run = |kind: Option<PersonaKind>| {
        let retriever = &retriever;
        let storage = storage.as_ref();
        let cfg = &cfg;
        async move {
            assemble_recall(RecallInput {
                retriever,
                keyword_mirror: &RwLock::new(KeywordService::new()),
                storage,
                embedding: None,
                query: "边界",
                persona_uid: Some("char-0001"),
                persona_kind: kind,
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
            .await
        }
    };

    let user = run(Some(PersonaKind::User)).await;
    assert_eq!(user.fused_count, 1, "融合层应命中事件");
    assert_eq!(
        user.filtered_count, 1,
        "share=0.4 达 user 阈值（0.3）应保留"
    );

    let char_kind = run(Some(PersonaKind::Char)).await;
    assert_eq!(
        char_kind.filtered_count, 0,
        "share=0.4 低于 char 阈值（0.5）应过滤"
    );

    let unknown = run(None).await;
    assert_eq!(unknown.filtered_count, 0, "类型未知按最严阈值过滤");
}
