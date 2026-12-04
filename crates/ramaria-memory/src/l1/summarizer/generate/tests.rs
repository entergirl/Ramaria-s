//! crates/ramaria-memory/src/l1/summarizer/generate/tests.rs - 生成与实体槽位单测
//!
//! 设计特点:
//! - 覆盖字段级降级抽取、实体归一、旧格式回退与合并规则。
//! - 覆盖 summarize_session 落库后的 context_json：实体写入、缺省回退和旧行保持。
//! - LLM 走 mock provider，存储走 MockStorage，不依赖真实模型与数据库。
//! - 断言只落在可观察输出（保存行的 context_json）与归一结果上。

use super::*;
use crate::l1::mock::{MockLlmProvider, MockStorage, make_msg};
use crate::l1::summarizer::L1SummarizerConfig;
use ramaria_core::types::MessageRole;

// =========================================================
// 字段级降级
// =========================================================

/// 缺逗号的响应仍能按字段抽出摘要与数值。
#[test]
fn recovers_fields_without_commas() {
    let raw = r#"{"summary": "测试摘要"
"keywords": "甲, 乙"
"valence": "0.5"
"salience": 0.75
"situation_strength": 4}"#;
    let parsed = recover_summary_fields(raw).expect("应能抽取字段");
    assert_eq!(parsed.summary.as_deref(), Some("测试摘要"));
    assert_eq!(parsed.keywords.as_deref(), Some("甲, 乙"));
    assert_eq!(parsed.valence, Some(0.5));
    assert_eq!(parsed.salience, Some(0.75));
    assert_eq!(parsed.situation_strength, Some(4));
    assert!(parsed.evidence_notes.is_none());
    assert!(parsed.entities.is_none());
}

/// 缺少 summary 时不降级。
#[test]
fn rejects_without_summary() {
    assert!(recover_summary_fields(r#"{"keywords": "甲"}"#).is_none());
    assert!(recover_summary_fields(r#"{"summary": "  "}"#).is_none());
}

// =========================================================
// 实体归一
// =========================================================

/// 合法实体对象按三类收集，去空白、去重并保持模型输出顺序。
#[test]
fn normalize_entities_keeps_categories_in_order() {
    let value = serde_json::json!({
        "persons": [" 小林 ", "小雨", "小林"],
        "works": ["《牡丹图》"],
        "numbers": ["3 月 8 日", "两种"]
    });
    let slots = normalize_entities(Some(&value)).expect("应识别实体");
    assert_eq!(slots.persons, vec!["小林", "小雨"]);
    assert_eq!(slots.works, vec!["《牡丹图》"]);
    assert_eq!(slots.numbers, vec!["3 月 8 日", "两种"]);
}

/// 非对象、分类非数组、非字符串元素与空白项被忽略；三类全空回退 None。
#[test]
fn normalize_entities_rejects_invalid_shapes() {
    assert!(normalize_entities(None).is_none());
    assert!(normalize_entities(Some(&serde_json::json!("entities"))).is_none());
    assert!(normalize_entities(Some(&serde_json::json!({"persons": "小林"}))).is_none());
    assert!(
        normalize_entities(Some(&serde_json::json!({
            "persons": [1, null, "  "],
            "works": [],
            "numbers": []
        })))
        .is_none()
    );
}

/// 单类最多保留 20 条，单条超长按字符截断。
#[test]
fn normalize_entities_caps_count_and_length() {
    let long = "长".repeat(60);
    let mut persons = vec![serde_json::json!(long)];
    persons.extend((0..24).map(|index| serde_json::json!(format!("p{index}"))));
    let value = serde_json::json!({ "persons": persons });

    let slots = normalize_entities(Some(&value)).expect("应识别实体");
    assert_eq!(slots.persons.len(), 20, "单类最多保留 20 条");
    assert_eq!(
        slots.persons[0].chars().count(),
        ENTITY_ITEM_MAX_CHARS,
        "超长实体按字符截断"
    );
}

// =========================================================
// 合并进 context_json
// =========================================================

/// 合并时保留原有 chat_partners，三类实体按对象写出（空类也保留空数组）。
#[test]
fn merge_context_entities_preserves_existing_keys() {
    let slots = EntitySlots {
        persons: vec!["小林".into()],
        works: vec![],
        numbers: vec!["800".into()],
    };
    let merged = merge_context_entities(Some(r#"{"chat_partners":["user-0001"]}"#), Some(&slots))
        .expect("应有输出");
    let value: serde_json::Value = serde_json::from_str(&merged).expect("应为合法 JSON");
    assert_eq!(value["chat_partners"][0], "user-0001");
    assert_eq!(value["entities"]["persons"][0], "小林");
    assert_eq!(value["entities"]["works"].as_array().map(Vec::len), Some(0));
    assert_eq!(value["entities"]["numbers"][0], "800");
}

/// 无基线时新建对象；基线非法、无实体、双空各自按原样回退。
#[test]
fn merge_context_entities_falls_back_verbatim() {
    let slots = EntitySlots {
        persons: vec!["小林".into()],
        ..Default::default()
    };
    let created = merge_context_entities(None, Some(&slots)).expect("应创建对象");
    let value: serde_json::Value = serde_json::from_str(&created).expect("应为合法 JSON");
    assert_eq!(value["entities"]["persons"][0], "小林");

    let invalid = "{not json";
    assert_eq!(
        merge_context_entities(Some(invalid), Some(&slots)).as_deref(),
        Some(invalid)
    );

    let base = r#"{"chat_partners":["user-0001"]}"#;
    assert_eq!(
        merge_context_entities(Some(base), None).as_deref(),
        Some(base),
        "无实体时保持现行格式"
    );
    assert_eq!(merge_context_entities(None, None), None);
}

// =========================================================
// 生成到落库
// =========================================================

/// 构造摘要配置。
fn config(context_json: Option<&str>) -> L1SummarizerConfig {
    L1SummarizerConfig {
        persona_uid: Some("char-0001".into()),
        context_json: context_json.map(str::to_string),
        situation_strength: None,
        temperature: 0.3,
        max_tokens: 2048,
        user_prefix: "用户：".into(),
        assistant_prefix: "助手：".into(),
        utt_splitter: None,
        fanout_others: false,
        fanout_include_self: false,
        target_projection: false,
        prior_context_threshold: 20,
        prior_context_max_chars: 1500,
    }
}

/// 构造 mock LLM 响应；entities 为 None 时不输出该字段。
fn response(entities: Option<serde_json::Value>) -> String {
    let mut value = serde_json::json!({
        "summary": "用户确认了《牡丹图》的展期",
        "keywords": "展期,绣品",
        "time_period": "上午",
        "atmosphere": "平静",
        "valence": 0.0,
        "salience": 0.5,
        "evidence_notes": []
    });
    if let Some(entities) = entities {
        value["entities"] = entities;
    }
    value.to_string()
}

/// 跑一次整会话摘要，返回落库行的 context_json。
async fn saved_context(response: String, context_json: Option<&str>) -> Option<String> {
    let session_id = Uuid::new_v4();
    let storage = MockStorage::new();
    storage.add_messages(
        session_id,
        vec![
            make_msg(
                session_id,
                MessageRole::User,
                "《牡丹图》的展期到 3 月 8 日，记得提醒我",
            ),
            make_msg(session_id, MessageRole::Assistant, "好，我记下了"),
        ],
    );
    let llm = MockLlmProvider::new("test-model");
    llm.set_response(response);
    let summarizer = L1Summarizer::new(&llm, &storage, config(context_json));
    summarizer
        .summarize_session(session_id)
        .await
        .expect("整会话摘要应成功");

    let saved = storage.saved_l1_entries();
    assert_eq!(saved.len(), 1, "应保存 1 条 L1");
    saved[0].context_json.clone()
}

/// 模型返回实体时写入 context_json，且保留构造阶段注入的 chat_partners。
#[tokio::test]
async fn summarize_session_writes_entities_into_context_json() {
    let base = r#"{"chat_partners":["user-0001"]}"#;
    let context_json = saved_context(
        response(Some(serde_json::json!({
            "persons": ["小林"],
            "works": ["《牡丹图》"],
            "numbers": ["3 月 8 日"]
        }))),
        Some(base),
    )
    .await
    .expect("应写入 context_json");

    let value: serde_json::Value = serde_json::from_str(&context_json).expect("应为合法 JSON");
    assert_eq!(value["chat_partners"][0], "user-0001");
    assert_eq!(value["entities"]["persons"][0], "小林");
    assert_eq!(value["entities"]["works"][0], "《牡丹图》");
    assert_eq!(value["entities"]["numbers"][0], "3 月 8 日");
}

/// 模型缺实体或实体非法时回退现行格式：原有 context_json 逐字符不变。
#[tokio::test]
async fn summarize_session_keeps_legacy_context_without_entities() {
    let base = r#"{"chat_partners":["user-0001"]}"#;
    for entities in [
        None,
        Some(serde_json::json!("bad")),
        Some(serde_json::json!({})),
    ] {
        assert_eq!(
            saved_context(response(entities), Some(base))
                .await
                .as_deref(),
            Some(base),
            "缺省 / 非法实体不得改写现有 context_json"
        );
    }

    // 无基线与无实体时保持 None（现行默认）
    assert_eq!(saved_context(response(None), None).await, None);
}
