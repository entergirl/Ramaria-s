//! crates/ramaria-service/src/browse/search/tests.rs - 全库记忆搜索用例测试
//!
//! 设计特点:
//! - 关键词模式：三表映射、关键词拆分、分页与 exact total
//! - 空白查询与超长查询的边界语义
//! - 语义模式在无嵌入 provider 时回退关键词并带降级标记
//!
//! 安全约束:
//! - 真实 SQLite 临时库；合成数据；不访问网络、不写真实用户数据。

use super::*;
use crate::test_support::{engine_with_db, seed_l1, seed_persona};
use ramaria_core::traits::StoreCrud;
use ramaria_core::types::{FactSource, MemoryEvent, PersonaFact, ProfileField};

/// 造一条事件（关键词 / 创建时间可控）。
async fn seed_event(
    storage: &ramaria_storage::SqliteStorage,
    persona: &str,
    title: &str,
    start: i64,
) -> i64 {
    let mut event = MemoryEvent::new(
        persona.to_string(),
        title.to_string(),
        format!("{title}的摘要"),
        start,
        start + 1_000,
    );
    event.keywords = Some("爬山".to_string());
    event.created_at = start;
    storage.save_event(&event).await.expect("写入事件应成功")
}

/// 造一条知识事实（创建时间可控）。
async fn seed_fact(
    storage: &ramaria_storage::SqliteStorage,
    persona: &str,
    content: &str,
    created_at: i64,
) -> i64 {
    let mut fact = PersonaFact::new(
        persona.to_string(),
        ProfileField::Interests,
        content.to_string(),
        FactSource::Manual,
    );
    fact.created_at = created_at;
    fact.updated_at = created_at;
    storage.save_fact(&fact).await.expect("写入事实应成功")
}

/// 关键词模式：三表命中映射、关键词拆分与分页。
#[tokio::test]
async fn keyword_search_maps_three_tables_and_paginates() {
    let (engine, storage, dir) = engine_with_db("search-keyword").await;
    seed_persona(&storage, "char-0001").await;
    seed_l1(
        &storage,
        "char-0001",
        "一起去爬山",
        Some("爬山,周末"),
        3_000,
    )
    .await;
    seed_event(&storage, "char-0001", "爬山计划", 2_000).await;
    seed_fact(&storage, "char-0001", "喜欢爬山", 1_000).await;

    let page = engine
        .search_memories(MemorySearchRequest {
            query: " 爬山 ".to_string(),
            persona: None,
            mode: MemorySearchMode::Keyword,
            limit: 2,
            offset: 0,
        })
        .await
        .expect("关键词搜索应成功");

    assert_eq!(page.mode, MemorySearchMode::Keyword);
    assert!(page.degraded.is_none());
    assert_eq!(page.total, 3, "关键词模式 total 为精确总数");
    assert_eq!(page.items.len(), 2);
    assert!(page.has_more, "还有一条事实未返回");

    let first = &page.items[0];
    assert_eq!(first.kind, "l1");
    assert_eq!(first.title, "", "L1 无时段时标题为空串");
    assert_eq!(first.summary, "一起去爬山");
    assert_eq!(first.keywords, vec!["爬山", "周末"]);
    assert!(first.score.is_none(), "关键词模式无融合分");
    assert_eq!(page.items[1].kind, "l2");
    assert_eq!(page.items[1].title, "爬山计划");

    let page2 = engine
        .search_memories(MemorySearchRequest {
            query: "爬山".to_string(),
            persona: Some("char-0001".to_string()),
            mode: MemorySearchMode::Keyword,
            limit: 2,
            offset: 2,
        })
        .await
        .expect("第二页应成功");
    assert_eq!(page2.total, 3);
    assert_eq!(page2.items.len(), 1);
    assert!(!page2.has_more);
    assert_eq!(page2.items[0].kind, "fact");
    assert_eq!(page2.items[0].title, "兴趣爱好", "事实标题取字段中文名");
    assert_eq!(page2.items[0].summary, "喜欢爬山");

    let _ = std::fs::remove_dir_all(&dir);
}

/// 空白查询返回空页（不报错）；超长查询报业务校验错误。
#[tokio::test]
async fn blank_and_overlong_queries_follow_boundary_rules() {
    let (engine, storage, dir) = engine_with_db("search-boundary").await;
    seed_persona(&storage, "char-0001").await;
    seed_fact(&storage, "char-0001", "喜欢爬山", 1_000).await;

    let empty = engine
        .search_memories(MemorySearchRequest {
            query: "   ".to_string(),
            persona: None,
            mode: MemorySearchMode::Keyword,
            limit: 20,
            offset: 0,
        })
        .await
        .expect("空白查询应返回空页");
    assert_eq!(empty.total, 0);
    assert!(empty.items.is_empty());
    assert!(!empty.has_more);
    assert_eq!(empty.mode, MemorySearchMode::Keyword);

    let overlong = engine
        .search_memories(MemorySearchRequest {
            query: "词".repeat(MAX_SEARCH_QUERY_CHARS + 1),
            persona: None,
            mode: MemorySearchMode::Keyword,
            limit: 20,
            offset: 0,
        })
        .await
        .expect_err("超长查询应被拒绝");
    assert_eq!(overlong.category(), "validation");
    assert!(
        overlong.to_string().contains("200"),
        "错误文案应说明字数上限: {overlong}"
    );

    // 空串人格按全库处理（不把空串当作一个真实 uid）
    let all = engine
        .search_memories(MemorySearchRequest {
            query: "爬山".to_string(),
            persona: Some(String::new()),
            mode: MemorySearchMode::Keyword,
            limit: 20,
            offset: 0,
        })
        .await
        .expect("空串人格应按全库搜索");
    assert_eq!(all.total, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

/// 语义模式：无嵌入 provider 时回退关键词，并标记降级原因。
#[tokio::test]
async fn semantic_without_embedding_falls_back_to_keyword() {
    let (engine, storage, dir) = engine_with_db("search-semantic-fallback").await;
    seed_persona(&storage, "char-0001").await;
    seed_l1(&storage, "char-0001", "一起去爬山", None, 2_000).await;
    seed_fact(&storage, "char-0001", "喜欢爬山", 1_000).await;

    let page = engine
        .search_memories(MemorySearchRequest {
            query: "爬山".to_string(),
            persona: Some("char-0001".to_string()),
            mode: MemorySearchMode::Semantic,
            limit: 20,
            offset: 0,
        })
        .await
        .expect("语义降级应成功");

    assert_eq!(page.mode, MemorySearchMode::Keyword, "实际执行为关键词");
    assert_eq!(page.degraded.as_deref(), Some("semantic_unavailable"));
    assert_eq!(page.total, 2, "关键词结果仍可用");
    assert!(page.items.iter().all(|item| item.score.is_none()));

    let _ = std::fs::remove_dir_all(&dir);
}

/// 请求条数：0 取缺省（20），超过上限收敛到 50。
#[test]
fn limit_normalization_clamps_to_bounds() {
    assert_eq!(normalize_limit(0), DEFAULT_SEARCH_LIMIT);
    assert_eq!(normalize_limit(7), 7);
    assert_eq!(normalize_limit(MAX_SEARCH_LIMIT + 30), MAX_SEARCH_LIMIT);
}
