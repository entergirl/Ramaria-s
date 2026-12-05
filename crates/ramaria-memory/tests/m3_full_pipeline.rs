//! M3 全链路集成测试：mock LLM + fixture L1 → 事件提取 → motives/关系记录
//!
//! 验收要求：mock LLM + mock embedding + fixture L1 clusters → TopicBatcher →
//! ContextRetriever → 事件提取 → 验证：events 含 motives + event_relations 有记录
//! （≥3 种关系类型）。
//!
//! 链路（真实 SQLite + mock LLM）：
//!   内存库 + migrations → 创建 persona/session → 保存 50 条未吸收 L1（3 主题）
//!   → Retriever 索引（供 ContextRetriever 补充上下文）
//!   → EventExtractor::extract_events（TopicBatcher 聚类 → 每簇 LLM → 事件+关系入库）
//!   → 断言 events 含 motives + event_relations ≥ 3 种关系类型 + absorbed 标记。

mod common;

use common::{MockLlm, create_persona, create_session, make_l1, mem_storage};
use ramaria_core::traits::{StorageBackend, StoreCrud, StoreInfrastructure};
use ramaria_core::types::now_ms;
use ramaria_memory::event::{EventExtractor, EventExtractorConfig};
use ramaria_memory::retriever::{L1DocView, Retriever};
use uuid::Uuid;

/// mock LLM 回复：2 个事件（含 motives）+ 3 种关系。
const MOCK_LLM_RESPONSE: &str = r#"{
  "events": [
    {
      "title": "项目延期讨论",
      "summary": "用户讨论项目延期安排，需求变更频繁。",
      "keywords": "工作,项目,延期",
      "participants": ["用户"],
      "confidence": 0.8,
      "salience": 0.7,
      "valence": -0.2,
      "presentation": "subjective",
      "share": 0.6,
      "attitude": null,
      "motives": ["责任压力", "时间管理"]
    },
    {
      "title": "跑步计划",
      "summary": "用户制定每周三次的晨跑计划。",
      "keywords": "健身,跑步,计划",
      "participants": ["用户"],
      "confidence": 0.7,
      "salience": 0.6,
      "valence": 0.5,
      "presentation": "objective",
      "share": 0.4,
      "attitude": null,
      "motives": ["自我提升"]
    },
    {
      "title": "餐厅推荐",
      "summary": "用户分享周末去过的餐厅。",
      "keywords": "美食,餐厅",
      "participants": ["用户"],
      "confidence": 0.9,
      "salience": 0.5,
      "valence": 0.6,
      "presentation": "subjective",
      "share": 0.7,
      "attitude": null,
      "motives": ["社交分享"]
    }
  ],
  "relations": [
    {"from_index": 0, "to_index": 1, "kind": "CausedBy", "weight": 0.6},
    {"from_index": 0, "to_index": 2, "kind": "PartOf", "weight": 0.5},
    {"from_index": 1, "to_index": 2, "kind": "Timeline", "weight": 0.4}
  ]
}"#;

/// 构造两阶段 mock：按「候选枚举 + 字段展开」成对入队，逐簇消费。
///
/// 说明:
/// - 队列耗尽后回退空回复（候选解析失败 → 降级），异常多出的调用会被
///   `call_count` 断言暴露，而不是静默复用上一条响应。
fn two_phase_llm(pairs: &[(&str, &str)]) -> MockLlm {
    let llm = MockLlm::new("");
    let mut queue = Vec::with_capacity(pairs.len() * 2);
    for (candidates, expansion) in pairs {
        queue.push(candidates.to_string());
        queue.push(expansion.to_string());
    }
    llm.set_responses(queue);
    llm
}

/// 构造候选枚举响应：来源序号按条目位置轮转到 1..=5。
fn candidates_json(entries: &[(&str, &str, f64)]) -> String {
    let items: Vec<String> = entries
        .iter()
        .enumerate()
        .map(|(i, (title, summary, confidence))| {
            format!(
                r#"{{"title":"{title}","summary":"{summary}","source_l1_indexes":[{}],"confidence":{confidence}}}"#,
                i % 5 + 1
            )
        })
        .collect();
    format!(r#"{{"candidates":[{}]}}"#, items.join(","))
}

/// 构造字段展开响应：事件数由入参决定，motives 非空、attitude 为空（避免额外 paraphrase 调用）。
fn expansion_json(entries: &[(&str, &str)]) -> String {
    let events: Vec<String> = entries
        .iter()
        .map(|(title, summary)| {
            format!(
                r#"{{"title":"{title}","summary":"{summary}","keywords":"测试,事件","confidence":0.8,"salience":0.5,"valence":0.0,"presentation":"objective","share":0.5,"attitude":null,"motives":["归属"]}}"#
            )
        })
        .collect();
    format!(r#"{{"events":[{}]}}"#, events.join(","))
}

/// 与 `MOCK_LLM_RESPONSE` 对应的候选枚举响应（3 条候选，供按位置展开）。
const MOCK_CANDIDATES_RESPONSE: &str = r#"{
  "candidates": [
    {"title": "项目延期讨论", "summary": "用户讨论项目延期安排，需求变更频繁。", "source_l1_indexes": [1, 2], "confidence": 0.8},
    {"title": "跑步计划", "summary": "用户制定每周三次的晨跑计划。", "source_l1_indexes": [3], "confidence": 0.7},
    {"title": "餐厅推荐", "summary": "用户分享周末去过的餐厅。", "source_l1_indexes": [4], "confidence": 0.9}
  ]
}"#;

/// 构造 3 主题 × 17 条 = 51 条未吸收 L1（跨主题关键词无交集）。
async fn seed_l1s(storage: &impl StorageBackend, session_id: Uuid, persona_uid: &str) -> Vec<Uuid> {
    let topics: [(&str, &[&str]); 3] = [
        ("工作", &["工作", "项目", "会议"]),
        ("健身", &["健身", "跑步", "运动"]),
        ("美食", &["美食", "餐厅", "做饭"]),
    ];
    let base = now_ms() - 30 * 24 * 3600 * 1000;
    let mut ids = Vec::new();
    let mut idx = 0i64;
    for (prefix, kws) in topics {
        for i in 0..17 {
            let l1 = make_l1(
                session_id,
                &format!("{prefix} 摘要{i}"),
                &kws.join(","),
                persona_uid,
                0.5 + (i as f64) * 0.01,
                base + idx * 60_000,
            );
            let id = l1.id;
            storage.save_memory_l1(&l1).await.expect("保存 L1 失败");
            ids.push(id);
            idx += 1;
        }
    }
    ids
}

/// 构建带关键词索引的 Retriever（供 ContextRetriever 补充上下文）。
fn build_retriever(persona_uid: &str, l1s: &[(Uuid, String, String)]) -> Retriever {
    let mut retriever = Retriever::new();
    for (id, summary, keywords) in l1s {
        retriever.index_l1(&L1DocView {
            evidence_notes: Vec::new(),
            id: *id,
            summary: summary.clone(),
            keywords: Some(keywords.clone()),
            persona_uid: Some(persona_uid.to_string()),
            created_at: now_ms(),
            occurred_at: now_ms(),
            salience: 0.6,
            last_accessed_at: None,
        });
    }
    retriever
}

/// 全链路验收主路径：50+ 条 L1 → 事件提取 → events 含 motives + relations ≥ 3 种。
#[tokio::test]
async fn full_pipeline_extracts_events_with_motives_and_relations() {
    let storage = mem_storage().await;
    let persona_uid = create_persona(&storage, "char-e2e", "测试角色").await;
    let session = create_session(&storage, Some(&persona_uid)).await;
    let l1_ids = seed_l1s(&storage, session.id, &persona_uid).await;
    assert!(l1_ids.len() >= 50, "fixture 应 ≥ 50 条未吸收 L1");

    // 未吸收 L1 全部可见（触发条件 A：≥ 5）
    let unabsorbed = storage
        .list_unabsorbed_l1(&persona_uid)
        .await
        .expect("查询未吸收 L1 失败");
    assert_eq!(unabsorbed.len(), l1_ids.len());

    // Retriever 索引（提供补充上下文）
    let retriever = build_retriever(
        &persona_uid,
        &unabsorbed
            .iter()
            .map(|l| {
                (
                    l.id,
                    l.summary.clone(),
                    l.keywords.clone().unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>(),
    );

    // EventExtractor + ContextRetriever（3 个主题簇，每簇一次候选 + 一次展开）
    let llm = two_phase_llm(&[
        (MOCK_CANDIDATES_RESPONSE, MOCK_LLM_RESPONSE),
        (MOCK_CANDIDATES_RESPONSE, MOCK_LLM_RESPONSE),
        (MOCK_CANDIDATES_RESPONSE, MOCK_LLM_RESPONSE),
    ]);
    let config = EventExtractorConfig {
        // 每簇最多 5 个事件，relations 索引引用 events 数组（3 条事件 + 3 条关系安全）
        max_events: 5,
        ..EventExtractorConfig::default()
    };
    let mut extractor = EventExtractor::new(&llm, &storage, config);
    extractor.set_retriever(&retriever);

    let events = extractor
        .extract_events(&persona_uid)
        .await
        .expect("事件提取失败");

    assert_eq!(llm.call_count(), 6, "每簇应两次调用（候选枚举 + 字段展开）");

    // 1) 事件已提取且 motives 非空
    assert!(!events.is_empty(), "应提取到事件");
    for ev in &events {
        let motives = ev.motives.as_deref().unwrap_or("");
        assert!(
            !motives.trim().is_empty(),
            "事件 '{}' 应含 motives，实际: {:?}",
            ev.title,
            ev.motives
        );
    }

    // 2) event_relations 有记录且 ≥ 3 种关系类型
    let relations = storage
        .list_event_relations_by_persona(&persona_uid)
        .await
        .expect("查询事件关系失败");
    let kinds: std::collections::HashSet<String> = relations
        .iter()
        .map(|r| r.kind.as_str().to_string())
        .collect();
    assert!(
        kinds.len() >= 3,
        "应至少 3 种关系类型，实际 {} 种: {:?}",
        kinds.len(),
        kinds
    );
    for k in &kinds {
        assert_ne!(*k, "RelatedTo", "不应降级为默认 RelatedTo");
    }

    // 3) 事件溯源写入（event_sources）与 L1 absorbed 标记
    // 关系两端都应引用真实提取的事件 ID（FK→memory_events.id），而非 0/占位值
    let event_ids: std::collections::HashSet<i64> = events.iter().map(|e| e.id).collect();
    assert!(
        event_ids.len() == events.len() && !event_ids.contains(&0),
        "提取事件应携带非 0 的真实存储 ID"
    );
    for rel in &relations {
        assert!(
            event_ids.contains(&rel.from_id),
            "关系 from_id={} 应引用真实提取事件 ID",
            rel.from_id
        );
        assert!(
            event_ids.contains(&rel.to_id),
            "关系 to_id={} 应引用真实提取事件 ID",
            rel.to_id
        );
    }
    let remaining = storage
        .list_unabsorbed_l1(&persona_uid)
        .await
        .expect("查询未吸收 L1 失败");
    assert!(
        remaining.is_empty(),
        "全部 L1 应标记 absorbed，剩余 {} 条",
        remaining.len()
    );

    // 4) ContextRetriever 参与：LLM 最近请求 prompt 含补充上下文段落
    // 注：当前 ContextRetriever 无"排除当前簇"逻辑，簇内 L1 自身也会被召回；
    //     若未来增加簇排除优化，此断言需同步调整（依赖该耦合）。
    let last = llm.last_request().expect("应至少有一次 LLM 调用");
    assert!(
        last.user_message.contains("补充背景") || last.user_message.contains("仅供背景参考"),
        "prompt 应含补充上下文段落"
    );
}

/// 触发条件校验：未吸收 L1 < 5 时不提取（条件 A 不满足）。
#[tokio::test]
async fn trigger_not_fired_below_threshold() {
    let storage = mem_storage().await;
    let persona_uid = create_persona(&storage, "char-thresh", "阈值角色").await;
    let session = create_session(&storage, Some(&persona_uid)).await;

    // 仅 2 条未吸收 L1（< trigger_count=5）
    for i in 0..2 {
        storage
            .save_memory_l1(&make_l1(
                session.id,
                &format!("少量摘要{i}"),
                "测试",
                &persona_uid,
                0.5,
                now_ms(),
            ))
            .await
            .unwrap();
    }

    let llm = MockLlm::new(MOCK_LLM_RESPONSE);
    let mut extractor = EventExtractor::new(&llm, &storage, EventExtractorConfig::default());
    let events = extractor
        .extract_events(&persona_uid)
        .await
        .expect("触发检查不应失败");
    assert!(events.is_empty(), "低于阈值不应触发提取");
}

/// 降级路径：LLM 返回非法 JSON → 生成降级事件（不阻塞管线）。
#[tokio::test]
async fn llm_failure_degrades_to_builtin_event() {
    let storage = mem_storage().await;
    let persona_uid = create_persona(&storage, "char-degrade", "降级角色").await;
    let session = create_session(&storage, Some(&persona_uid)).await;

    for i in 0..6 {
        storage
            .save_memory_l1(&make_l1(
                session.id,
                &format!("降级摘要{i}"),
                "降级,测试",
                &persona_uid,
                0.5,
                now_ms() - 10_000 + i as i64 * 1000,
            ))
            .await
            .unwrap();
    }

    // 非法 JSON → 候选枚举解析失败 → degrade_cluster（不进入展开阶段）
    let llm = MockLlm::new("这不是 JSON");
    let mut extractor = EventExtractor::new(&llm, &storage, EventExtractorConfig::default());
    let events = extractor
        .extract_events(&persona_uid)
        .await
        .expect("降级路径不应失败");
    assert!(!events.is_empty(), "降级应产出内置事件");
    assert_eq!(llm.call_count(), 1, "候选阶段失败后不再发起展开调用");
}

// =========================================================
// v1.5 L2 聚类去重指纹（三层生成缓存 C）
// =========================================================

/// 同集合跳过：L1 集合已聚类且无产出（无簇）→ 登记指纹 →
/// 再次提取同集合直接跳过（不重复聚类、不调用 LLM）。
#[tokio::test]
async fn l2_fingerprint_same_set_no_cluster_skips_second_extraction() {
    let storage = mem_storage().await;
    let persona_uid = create_persona(&storage, "char-fp", "指纹角色").await;
    let session = create_session(&storage, Some(&persona_uid)).await;

    // 5 条关键词完全不同的未吸收 L1：满足触发阈值（≥5）但无法聚类成簇
    // （min_cluster_size=3，孤立点入 Pending Buffer 不成簇）→ "已聚类且无产出"。
    let topics = ["量子物理", "美食探店", "健身计划", "电影观感", "宠物养护"];
    for (i, topic) in topics.iter().enumerate() {
        storage
            .save_memory_l1(&make_l1(
                session.id,
                &format!("{topic}摘要{i}"),
                topic,
                &persona_uid,
                0.5,
                now_ms() - 60_000 + i as i64 * 1000,
            ))
            .await
            .unwrap();
    }

    let llm = MockLlm::new("{\"events\": []}");
    let mut extractor = EventExtractor::new(&llm, &storage, EventExtractorConfig::default());

    // 第一次：聚类无簇产出 → 登记指纹，不应有任何 LLM 调用
    let events = extractor
        .extract_events(&persona_uid)
        .await
        .expect("首次提取成功");
    assert!(events.is_empty());
    assert_eq!(llm.call_count(), 0, "无簇产出时不应调用 LLM");

    // 第二次：同集合 → 指纹命中 → 直接跳过（不重复聚类、不调 LLM）
    let calls_before = llm.call_count();
    let events2 = extractor
        .extract_events(&persona_uid)
        .await
        .expect("二次提取成功");
    assert!(events2.is_empty());
    assert_eq!(
        llm.call_count(),
        calls_before,
        "同集合应跳过：不重复聚类、不调用 LLM"
    );
}

/// 集合变更重聚类：同集合跳过之后新增 L1 → 集合指纹变化 →
/// 自动重新聚类（LLM 调用恢复，不被旧指纹误拦）。
#[tokio::test]
async fn l2_fingerprint_set_change_reclusters() {
    let storage = mem_storage().await;
    let persona_uid = create_persona(&storage, "char-fp2", "指纹角色二").await;
    let session = create_session(&storage, Some(&persona_uid)).await;

    let topics = ["量子物理", "美食探店", "健身计划", "电影观感", "宠物养护"];
    for (i, topic) in topics.iter().enumerate() {
        storage
            .save_memory_l1(&make_l1(
                session.id,
                &format!("{topic}摘要{i}"),
                topic,
                &persona_uid,
                0.5,
                now_ms() - 60_000 + i as i64 * 1000,
            ))
            .await
            .unwrap();
    }

    let llm = MockLlm::new("{\"events\": []}");
    let mut extractor = EventExtractor::new(&llm, &storage, EventExtractorConfig::default());

    // 第一次：无簇 → 登记指纹
    assert!(
        extractor
            .extract_events(&persona_uid)
            .await
            .unwrap()
            .is_empty()
    );
    // 第二次：同集合 → 跳过
    assert!(
        extractor
            .extract_events(&persona_uid)
            .await
            .unwrap()
            .is_empty()
    );
    let calls_after_skip = llm.call_count();
    assert_eq!(calls_after_skip, 0, "同集合跳过不应调用 LLM");

    // 集合变化：新增 1 条同主题 L1（可与前 5 条之一聚簇）→ 指纹变化 → 重新聚类
    storage
        .save_memory_l1(&make_l1(
            session.id,
            "量子物理摘要-新增",
            "量子物理",
            &persona_uid,
            0.5,
            now_ms(),
        ))
        .await
        .unwrap();

    let events = extractor
        .extract_events(&persona_uid)
        .await
        .expect("集合变更后提取成功");
    // 新集合中"量子物理"关键词有 2 条（< min_cluster_size=3），仍可能无簇；
    // 关键断言是 LLM 被重新调用（指纹失效），而非事件产出。
    let _ = events;
    assert!(
        llm.call_count() > calls_after_skip,
        "集合变更应触发重新聚类（旧指纹不应误拦）"
    );
}

/// 相似度去重：新提取事件与 persona 最近已有事件近似重复（≥ 阈值）→
/// 跳过保存（不重复入库），且全部去重后登记指纹。
#[tokio::test]
async fn l2_fingerprint_similar_event_deduped() {
    use ramaria_core::types::MemoryEvent;

    let storage = mem_storage().await;
    let persona_uid = create_persona(&storage, "char-dedup", "去重角色").await;
    let session = create_session(&storage, Some(&persona_uid)).await;

    // 预置 1 条已有事件（模拟此前已入库的同内容事件）
    let mut existing = MemoryEvent::new(
        persona_uid.clone(),
        "项目延期".into(),
        "用户讨论项目延期安排，需求变更频繁。".into(),
        now_ms() - 1000,
        now_ms(),
    );
    existing.keywords = Some("工作,项目,延期".into());
    storage.save_event(&existing).await.unwrap();

    // 5 条同主题 L1 → 1 个簇 → LLM 返回与已有事件完全相同内容的事件
    for i in 0..5 {
        storage
            .save_memory_l1(&make_l1(
                session.id,
                &format!("项目延期摘要{i}"),
                "工作,项目,延期",
                &persona_uid,
                0.5,
                now_ms() - 60_000 + i as i64 * 1000,
            ))
            .await
            .unwrap();
    }

    // 与预置事件 title/summary/keywords 完全一致 → 相似度 ≈ 1.0 → 判重
    const DUP_LLM_RESPONSE: &str = r#"{
      "events": [
        {
          "title": "项目延期",
          "summary": "用户讨论项目延期安排，需求变更频繁。",
          "keywords": "工作,项目,延期",
          "confidence": 0.8,
          "salience": 0.7,
          "valence": -0.2,
          "presentation": "subjective",
          "share": 0.6,
          "attitude": null
        }
      ]
    }"#;
    let llm = {
        let candidates =
            candidates_json(&[("项目延期", "用户讨论项目延期安排，需求变更频繁。", 0.8)]);
        two_phase_llm(&[(candidates.as_str(), DUP_LLM_RESPONSE)])
    };
    let mut extractor = EventExtractor::new(&llm, &storage, EventExtractorConfig::default());

    let events = extractor
        .extract_events(&persona_uid)
        .await
        .expect("提取成功");
    assert!(events.is_empty(), "近似重复事件应全部被去重跳过");

    // 库中事件数不变（仍只有预置的 1 条），未产生重复入库
    let recent = storage
        .list_recent_events(&persona_uid, 10)
        .await
        .expect("查询最近事件成功");
    assert_eq!(recent.len(), 1, "相似事件不应重复入库");
    assert_eq!(recent[0].title, "项目延期");
}

/// 关系位置映射回归：LLM 返回 3 事件 + 3 关系，其中 events[1] 与已有事件近似重复
/// 被去重跳过时——引用它的关系（0→1、1→2）必须丢弃，不得错误映射到其他事件；
/// 端点均保存的关系（0→2）照常写入。
#[tokio::test]
async fn l2_relations_remap_after_partial_dedup_skip() {
    use ramaria_core::types::MemoryEvent;

    let storage = mem_storage().await;
    let persona_uid = create_persona(&storage, "char-rel-dedup", "关系映射角色").await;
    let session = create_session(&storage, Some(&persona_uid)).await;

    // 预置 1 条已有事件：与 LLM 输出的 events[1] 完全一致 → 该位置将被去重跳过
    let mut existing = MemoryEvent::new(
        persona_uid.clone(),
        "失眠加重".into(),
        "用户因连续加班出现失眠症状，情绪低落。".into(),
        now_ms() - 1000,
        now_ms(),
    );
    existing.keywords = Some("工作压力,加班,失眠".into());
    storage.save_event(&existing).await.unwrap();

    // 5 条同主题 L1 → 单簇
    for i in 0..5 {
        storage
            .save_memory_l1(&make_l1(
                session.id,
                &format!("工作压力摘要{i}"),
                "工作,压力,加班",
                &persona_uid,
                0.5,
                now_ms() - 60_000 + i as i64 * 1000,
            ))
            .await
            .unwrap();
    }

    // 3 事件 + 3 关系；relations 索引引用 events 数组位置 0/1/2
    const RSP: &str = r#"{
      "events": [
        {"title":"项目上线","summary":"用户推动项目如期上线，团队协作顺利。","keywords":"工作,项目,上线","confidence":0.85,"salience":0.7,"valence":0.5,"presentation":"objective","share":0.6,"attitude":null},
        {"title":"失眠加重","summary":"用户因连续加班出现失眠症状，情绪低落。","keywords":"工作压力,加班,失眠","confidence":0.8,"salience":0.7,"valence":-0.5,"presentation":"objective","share":0.4,"attitude":null},
        {"title":"晨跑计划","summary":"用户打算每周晨跑三次改善状态。","keywords":"健身,跑步,计划","confidence":0.7,"salience":0.5,"valence":0.5,"presentation":"objective","share":0.5,"attitude":null}
      ],
      "relations": [
        {"from_index":0,"to_index":1,"kind":"CausedBy","weight":0.6,"detail":"上线压力导致失眠"},
        {"from_index":0,"to_index":2,"kind":"RelatedTo","weight":0.5,"detail":"恢复计划相关"},
        {"from_index":1,"to_index":2,"kind":"Timeline","weight":0.4,"detail":"先失眠后计划"}
      ]
    }"#;
    let llm = {
        let candidates = candidates_json(&[
            ("项目上线", "用户推动项目如期上线，团队协作顺利。", 0.85),
            ("失眠加重", "用户因连续加班出现失眠症状，情绪低落。", 0.8),
            ("晨跑计划", "用户打算每周晨跑三次改善状态。", 0.7),
        ]);
        two_phase_llm(&[(candidates.as_str(), RSP)])
    };
    let mut extractor = EventExtractor::new(&llm, &storage, EventExtractorConfig::default());

    let events = extractor
        .extract_events(&persona_uid)
        .await
        .expect("提取成功");

    // events[1] 与预置事件重复 → 被去重跳过：仅保存 events[0] 与 events[2]
    assert_eq!(events.len(), 2, "去重后应保存 2 条新事件");
    let titles: Vec<&str> = events.iter().map(|e| e.title.as_str()).collect();
    assert!(titles.contains(&"项目上线"));
    assert!(titles.contains(&"晨跑计划"));
    assert!(!titles.contains(&"失眠加重"), "重复事件不应入库");

    // 关系应仅剩 0→2（RelatedTo）；0→1、1→2 因端点未保存被丢弃
    let relations = storage
        .list_event_relations_by_persona(&persona_uid)
        .await
        .expect("查询关系成功");
    assert_eq!(
        relations.len(),
        1,
        "应仅写入端点均保存的 1 条关系，实际 {}",
        relations.len()
    );
    assert_eq!(relations[0].kind.as_str(), "RelatedTo", "仅 0→2 关系应写入");
}

// =========================================================
// 时间语义：事件起止与触发年龄按发生时间（发生时间为第一公民）
// =========================================================

/// 单事件响应（供时间语义用例复用）。
const SINGLE_EVENT_RESPONSE: &str = r#"{
  "events": [
    {
      "title": "项目讨论",
      "summary": "用户讨论了项目安排。",
      "keywords": "工作,项目",
      "confidence": 0.8,
      "salience": 0.6,
      "valence": 0.0,
      "presentation": "objective",
      "share": 0.5,
      "attitude": null
    }
  ]
}"#;

/// 事件起止按发生时间：L1 的登记时刻为现在、发生时间在 30 天前（背离），
/// 提取事件 start/end 应取发生时间的 min/max，而非登记时刻。
#[tokio::test]
async fn extract_event_time_range_uses_occurred_at() {
    let storage = mem_storage().await;
    let persona_uid = create_persona(&storage, "char-occ-range", "发生范围").await;
    let session = create_session(&storage, Some(&persona_uid)).await;
    let now = now_ms();
    let base = now - 30 * 24 * 3600 * 1000;

    // 5 条同主题 L1：created = now（登记），occurred 各不相同（发生）
    for i in 0..5i64 {
        let mut l1 = make_l1(
            session.id,
            &format!("工作讨论{i}"),
            "工作,项目",
            &persona_uid,
            0.5,
            now, // 登记时刻 = 现在
        );
        l1.occurred_at = Some(base + i * 3_600_000); // 发生时刻：base ~ base+4h
        storage.save_memory_l1(&l1).await.expect("保存 L1 失败");
    }

    let llm = {
        let candidates = candidates_json(&[("项目讨论", "用户讨论了项目安排。", 0.8)]);
        two_phase_llm(&[(candidates.as_str(), SINGLE_EVENT_RESPONSE)])
    };
    // 触发条件 A 禁用（count=100），条件 B 按发生时间年龄（30 天）触发
    let config = EventExtractorConfig {
        trigger_count: 100,
        ..EventExtractorConfig::default()
    };
    let mut extractor = EventExtractor::new(&llm, &storage, config);
    let events = extractor
        .extract_events(&persona_uid)
        .await
        .expect("提取应成功");

    assert_eq!(events.len(), 1, "应提取 1 条事件");
    assert_eq!(
        events[0].start, base,
        "事件 start 应取源 L1 发生时间 min（30 天前）"
    );
    assert_eq!(
        events[0].end,
        base + 4 * 3_600_000,
        "事件 end 应取源 L1 发生时间 max"
    );
    assert!(
        events[0].created_at >= now,
        "事件登记时刻仍为提取时刻（审计语义）"
    );
}

/// 触发年龄按发生时间：L1 登记时刻为现在、发生时间在 30 天前 → 条件 B 触发；
/// 对照：发生时间也是现在（年龄 < 7 天）→ 不触发。
#[tokio::test]
async fn extract_trigger_uses_occurred_at_age() {
    let storage = mem_storage().await;
    let persona_uid = create_persona(&storage, "char-occ-trigger", "发生触发").await;
    let session = create_session(&storage, Some(&persona_uid)).await;
    let now = now_ms();

    // 5 条同主题 L1：created 与 occurred 均在 30 天前
    for i in 0..5 {
        let mut l1 = make_l1(
            session.id,
            &format!("工作讨论{i}"),
            "工作,项目",
            &persona_uid,
            0.5,
            now - 30 * 24 * 3600 * 1000,
        );
        l1.occurred_at = Some(now - 30 * 24 * 3600 * 1000);
        storage.save_memory_l1(&l1).await.expect("保存 L1 失败");
    }

    let llm = MockLlm::new(SINGLE_EVENT_RESPONSE);
    let config = EventExtractorConfig {
        trigger_count: 100,
        ..EventExtractorConfig::default()
    };
    let mut extractor = EventExtractor::new(&llm, &storage, config);
    let events = extractor
        .extract_events(&persona_uid)
        .await
        .expect("提取应成功");
    assert!(!events.is_empty(), "发生时间年龄 30 天 ≥ 7 天应触发");

    // 对照：新库、occurred 与 created 均为现在（年龄 0）→ 条件 B 不触发
    let storage2 = mem_storage().await;
    let persona2 = create_persona(&storage2, "char-occ-fresh", "新近").await;
    let session2 = create_session(&storage2, Some(&persona2)).await;
    for i in 0..5 {
        let mut l1 = make_l1(
            session2.id,
            &format!("工作讨论{i}"),
            "工作,项目",
            &persona2,
            0.5,
            now,
        );
        l1.occurred_at = Some(now);
        storage2.save_memory_l1(&l1).await.expect("保存 L1 失败");
    }
    let llm2 = {
        let candidates = candidates_json(&[("项目讨论", "用户讨论了项目安排。", 0.8)]);
        two_phase_llm(&[(candidates.as_str(), SINGLE_EVENT_RESPONSE)])
    };
    let config2 = EventExtractorConfig {
        trigger_count: 100,
        ..EventExtractorConfig::default()
    };
    let mut extractor2 = EventExtractor::new(&llm2, &storage2, config2);
    let events2 = extractor2
        .extract_events(&persona2)
        .await
        .expect("提取应成功");
    assert!(events2.is_empty(), "发生时间年龄 0 < 7 天不应触发");
}

// =========================================================
// 两阶段契约：候选枚举（不设上限）→ 代码选择 → 字段展开
// =========================================================

/// 预置 5 条同主题未吸收 L1（构成单簇）。
async fn seed_single_cluster(storage: &impl StorageBackend, session_id: Uuid, persona_uid: &str) {
    for i in 0..5 {
        storage
            .save_memory_l1(&make_l1(
                session_id,
                &format!("工作讨论{i}"),
                "工作,项目",
                persona_uid,
                0.5,
                now_ms() - 60_000 + i as i64 * 1000,
            ))
            .await
            .expect("保存 L1 失败");
    }
}

/// 7 条候选 → 选中 5 条展开入库；全链路仅两次 LLM 调用。
#[tokio::test]
async fn two_phase_extracts_five_events_from_seven_candidates() {
    let storage = mem_storage().await;
    let persona_uid = create_persona(&storage, "char-seven", "七候选角色").await;
    let session = create_session(&storage, Some(&persona_uid)).await;
    seed_single_cluster(&storage, session.id, &persona_uid).await;

    let candidates = candidates_json(&[
        ("候选一", "第一条候选描述", 0.9),
        ("候选二", "第二条候选描述", 0.8),
        ("候选三", "第三条候选描述", 0.7),
        ("候选四", "第四条候选描述", 0.6),
        ("候选五", "第五条候选描述", 0.5),
        ("候选六", "第六条候选描述", 0.4),
        ("候选七", "第七条候选描述", 0.3),
    ]);
    let expansion = expansion_json(&[
        ("候选一", "第一条事件描述"),
        ("候选二", "第二条事件描述"),
        ("候选三", "第三条事件描述"),
        ("候选四", "第四条事件描述"),
        ("候选五", "第五条事件描述"),
    ]);
    let llm = two_phase_llm(&[(candidates.as_str(), expansion.as_str())]);
    let mut extractor = EventExtractor::new(&llm, &storage, EventExtractorConfig::default());

    let events = extractor
        .extract_events(&persona_uid)
        .await
        .expect("两阶段提取成功");

    assert_eq!(events.len(), 5, "7 条候选应按上限截断为 5 条事件");
    assert_eq!(llm.call_count(), 2, "候选 + 展开各一次");
    let titles: Vec<&str> = events.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(
        titles,
        vec!["候选一", "候选二", "候选三", "候选四", "候选五"]
    );
    let remaining = storage
        .list_unabsorbed_l1(&persona_uid)
        .await
        .expect("查询未吸收 L1 失败");
    assert!(remaining.is_empty(), "本簇 L1 应全部标记 absorbed");
}

/// 展开只返回 3 条（少于 5 条选中）→ 3 条完整 + 2 条候选骨架 fallback。
#[tokio::test]
async fn partial_expansion_uses_fallback_for_unmatched_candidates() {
    let storage = mem_storage().await;
    let persona_uid = create_persona(&storage, "char-partial", "部分展开角色").await;
    let session = create_session(&storage, Some(&persona_uid)).await;
    seed_single_cluster(&storage, session.id, &persona_uid).await;

    let candidates = candidates_json(&[
        ("候选一", "第一条候选描述", 0.9),
        ("候选二", "第二条候选描述", 0.8),
        ("候选三", "第三条候选描述", 0.7),
        ("候选四", "第四条候选描述", 0.6),
        ("候选五", "第五条候选描述", 0.5),
    ]);
    let expansion = expansion_json(&[
        ("候选一", "第一条事件描述"),
        ("候选二", "第二条事件描述"),
        ("候选三", "第三条事件描述"),
    ]);
    let llm = two_phase_llm(&[(candidates.as_str(), expansion.as_str())]);
    let mut extractor = EventExtractor::new(&llm, &storage, EventExtractorConfig::default());

    let events = extractor
        .extract_events(&persona_uid)
        .await
        .expect("部分展开不应失败");

    assert_eq!(events.len(), 5, "每条选中候选都应落一条事件");
    let with_motives = events
        .iter()
        .filter(|e| e.motives.as_deref().is_some_and(|m| !m.trim().is_empty()))
        .count();
    assert_eq!(with_motives, 3, "3 条完整展开事件应含 motives");

    let fallback: Vec<&ramaria_core::types::MemoryEvent> =
        events.iter().filter(|e| e.motives.is_none()).collect();
    assert_eq!(fallback.len(), 2, "未匹配候选应合成事件");
    assert!(fallback.iter().any(|e| e.title == "候选四"));
    assert!(fallback.iter().any(|e| e.title == "候选五"));
    let candidate_four = fallback.iter().find(|e| e.title == "候选四").unwrap();
    assert!(
        (candidate_four.confidence - 0.6).abs() < f64::EPSILON,
        "fallback 事件置信度应取候选值"
    );
    assert!(
        candidate_four.attitude.is_none(),
        "fallback 事件其余字段走默认值"
    );
}

/// 展开返回垃圾 → 5 条候选全部走 fallback，不整簇丢弃。
#[tokio::test]
async fn garbage_expansion_falls_back_for_all_candidates() {
    let storage = mem_storage().await;
    let persona_uid = create_persona(&storage, "char-garbage", "垃圾展开角色").await;
    let session = create_session(&storage, Some(&persona_uid)).await;
    seed_single_cluster(&storage, session.id, &persona_uid).await;

    let candidates = candidates_json(&[
        ("候选一", "第一条候选描述", 0.9),
        ("候选二", "第二条候选描述", 0.8),
        ("候选三", "第三条候选描述", 0.7),
        ("候选四", "第四条候选描述", 0.6),
        ("候选五", "第五条候选描述", 0.5),
    ]);
    let llm = two_phase_llm(&[(candidates.as_str(), "这不是 JSON")]);
    let mut extractor = EventExtractor::new(&llm, &storage, EventExtractorConfig::default());

    let events = extractor
        .extract_events(&persona_uid)
        .await
        .expect("展开失败不应导致整簇丢弃");

    assert_eq!(events.len(), 5, "5 条候选应全部合成事件");
    assert!(
        events.iter().all(|e| e.motives.is_none()),
        "fallback 事件不应含展开字段"
    );
    let titles: Vec<&str> = events.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(
        titles,
        vec!["候选一", "候选二", "候选三", "候选四", "候选五"]
    );
}

/// 候选枚举返回空数组 → 保持降级语义，生成一条混合事件（不新增伪事件类型）。
#[tokio::test]
async fn empty_candidates_degrade_to_single_event() {
    let storage = mem_storage().await;
    let persona_uid = create_persona(&storage, "char-empty-cand", "空候选角色").await;
    let session = create_session(&storage, Some(&persona_uid)).await;
    seed_single_cluster(&storage, session.id, &persona_uid).await;

    let llm = two_phase_llm(&[("{\"candidates\":[]}", "")]);
    let mut extractor = EventExtractor::new(&llm, &storage, EventExtractorConfig::default());

    let events = extractor
        .extract_events(&persona_uid)
        .await
        .expect("空候选走降级");

    assert_eq!(events.len(), 1, "空候选应产出单条降级事件");
    assert!(
        events[0].title.contains("混合事件"),
        "降级事件标题应标明混合事件，实际 {}",
        events[0].title
    );
    assert_eq!(llm.call_count(), 1, "无候选时不应发起展开调用");
}
