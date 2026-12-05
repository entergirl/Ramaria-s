//! crates/ramaria-storage/src/repo/search/tests.rs - 全库关键词搜索单元测试
//!
//! 设计特点:
//! - 三表命中、统一排序与分页（total 为分页前精确总数）
//! - LIKE 通配符按字面匹配（`%` / `_` 不误命中）
//! - persona 过滤三表一致；事实补充只返回 fact
//!
//! 安全约束:
//! - 全部数据为合成样例，不访问网络与真实用户数据。

use super::*;
use crate::database::init_test_pool;
use crate::repo;
use ramaria_core::types::{FactSource, MemoryEvent, MemoryL1, PersonaFact, ProfileField};
use sqlx::SqlitePool;
use uuid::Uuid;

/// 建 persona 与 session fixture（满足外键约束），返回 session id。
async fn setup_fixture(pool: &SqlitePool, persona: &str) -> Uuid {
    sqlx::query(
        "INSERT INTO personas (uid, name, kind, seq, source, created_at, updated_at) \
         VALUES (?, ?, 'char', 1, 'local', 0, 0)",
    )
    .bind(persona)
    .bind(persona)
    .execute(pool)
    .await
    .expect("插入 persona fixture 应成功");
    let session_id = Uuid::new_v4();
    sqlx::query("INSERT INTO sessions (id, started_at) VALUES (?, 0)")
        .bind(session_id.to_string())
        .execute(pool)
        .await
        .expect("插入 session fixture 应成功");
    session_id
}

/// 造一条 L1（summary / 关键词 / 发生时间可控）。
async fn seed_l1(
    pool: &SqlitePool,
    session_id: Uuid,
    persona: &str,
    summary: &str,
    keywords: &str,
    occurred_at: i64,
) -> Uuid {
    let mut l1 = MemoryL1::new(session_id, summary.to_string(), Some("夜间".to_string()));
    l1.keywords = Some(keywords.to_string());
    l1.persona_uid = Some(persona.to_string());
    l1.occurred_at = Some(occurred_at);
    l1.created_at = occurred_at;
    repo::memory_l1::save(pool, &l1)
        .await
        .expect("写入 L1 应成功");
    l1.id
}

/// 造一条 L2 事件（title / 摘要 / 关键词 / 开始时间可控）。
async fn seed_event(
    pool: &SqlitePool,
    persona: &str,
    title: &str,
    summary: &str,
    keywords: &str,
    start: i64,
) -> i64 {
    let mut event = MemoryEvent::new(
        persona.to_string(),
        title.to_string(),
        summary.to_string(),
        start,
        start + 1_000,
    );
    event.keywords = Some(keywords.to_string());
    event.created_at = start;
    repo::events::save_event(pool, &event)
        .await
        .expect("写入事件应成功")
}

/// 造一条知识事实（内容 / 关键词提示 / 创建时间可控）。
async fn seed_fact(
    pool: &SqlitePool,
    persona: &str,
    content: &str,
    keyword_hint: &str,
    created_at: i64,
) -> i64 {
    let mut fact = PersonaFact::new(
        persona.to_string(),
        ProfileField::Interests,
        content.to_string(),
        FactSource::Manual,
    );
    fact.keyword_hint = Some(keyword_hint.to_string());
    fact.created_at = created_at;
    fact.updated_at = created_at;
    repo::facts::save(pool, &fact)
        .await
        .expect("写入事实应成功")
}

/// 三表统一命中：时间倒序、同时间固定 kind 次序、fact 标题中文化。
#[tokio::test]
async fn keyword_search_hits_three_tables_in_unified_order() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    let sid = setup_fixture(&pool, "char-0001").await;
    let l1_id = seed_l1(&pool, sid, "char-0001", "一起去爬山", "爬山,周末", 3_000).await;
    let event_id = seed_event(
        &pool,
        "char-0001",
        "爬山计划",
        "计划周末爬山",
        "爬山",
        2_000,
    )
    .await;
    let fact_id = seed_fact(&pool, "char-0001", "喜欢爬山", "爬山", 1_000).await;

    let (hits, total) = keyword_search(&pool, "爬山", Some("char-0001"), 20, 0)
        .await
        .expect("关键词搜索应成功");
    assert_eq!(total, 3);
    let kinds: Vec<&str> = hits.iter().map(|h| h.kind.as_str()).collect();
    assert_eq!(kinds, vec!["l1", "l2", "fact"], "时间倒序");
    assert_eq!(hits[0].id, l1_id.to_string());
    assert_eq!(hits[1].id, event_id.to_string());
    assert_eq!(hits[2].id, fact_id.to_string());
    assert_eq!(hits[0].title, "夜间", "L1 标题取时段");
    assert_eq!(hits[1].title, "爬山计划", "L2 标题取事件标题");
    assert_eq!(hits[2].title, "兴趣爱好", "fact 标题取字段中文名");
    assert_eq!(hits[0].keywords.as_deref(), Some("爬山,周末"));
    assert_eq!(hits[2].summary, "喜欢爬山");
}

/// 关键词命中三表任一字段即可（摘要 / 标题 / 关键词列）。
#[tokio::test]
async fn keyword_search_matches_title_and_keyword_columns() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    let sid = setup_fixture(&pool, "char-0001").await;
    seed_l1(&pool, sid, "char-0001", "普通摘要", "登山,周末", 3_000).await;
    seed_event(&pool, "char-0001", "登山见闻", "普通摘要", "户外", 2_000).await;
    seed_fact(&pool, "char-0001", "每周去户外", "登山", 1_000).await;

    // 只在 L1 的 keywords 列命中
    let (hits, total) = keyword_search(&pool, "登山", Some("char-0001"), 20, 0)
        .await
        .expect("关键词搜索应成功");
    assert_eq!(total, 3, "L1 关键词列、L2 标题、fact 关键词提示均应命中");
    assert!(hits.iter().any(|h| h.kind == "l1"));
    assert!(hits.iter().any(|h| h.kind == "l2"));
    assert!(hits.iter().any(|h| h.kind == "fact"));
}

/// persona 过滤：三表统一按 persona_uid 隔离，全库口径不过滤。
#[tokio::test]
async fn keyword_search_filters_by_persona() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    let sid = setup_fixture(&pool, "char-0001").await;
    sqlx::query(
        "INSERT INTO personas (uid, name, kind, seq, source, created_at, updated_at) \
         VALUES ('char-0002', '另一角色', 'char', 2, 'local', 0, 0)",
    )
    .execute(&pool)
    .await
    .expect("插入第二人格应成功");
    seed_l1(&pool, sid, "char-0001", "一起去爬山", "", 3_000).await;
    seed_event(&pool, "char-0002", "爬山计划", "计划周末爬山", "", 2_000).await;
    seed_fact(&pool, "char-0002", "喜欢爬山", "", 1_000).await;

    let (hits, total) = keyword_search(&pool, "爬山", Some("char-0001"), 20, 0)
        .await
        .expect("关键词搜索应成功");
    assert_eq!(total, 1);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].persona_uid.as_deref(), Some("char-0001"));

    let (_, total_all) = keyword_search(&pool, "爬山", None, 20, 0)
        .await
        .expect("全库关键词搜索应成功");
    assert_eq!(total_all, 3, "全库不过滤 persona");
}

/// LIKE 转义：`%` 与 `_` 按字面匹配，不会把无关行全部命中。
#[tokio::test]
async fn like_wildcards_are_escaped() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    setup_fixture(&pool, "char-0001").await;
    seed_fact(&pool, "char-0001", "完成度100%", "", 3_000).await;
    seed_fact(&pool, "char-0001", "完全无关的内容", "", 2_000).await;
    seed_fact(&pool, "char-0001", "代号a_b", "", 1_000).await;
    seed_fact(&pool, "char-0001", "代号axb", "", 500).await;

    let (hits, total) = keyword_search(&pool, "100%", None, 20, 0)
        .await
        .expect("百分号查询应成功");
    assert_eq!(total, 1, "`%` 应按字面匹配，不得成为通配符");
    assert_eq!(hits[0].summary, "完成度100%");

    let (hits, total) = keyword_search(&pool, "a_b", None, 20, 0)
        .await
        .expect("下划线查询应成功");
    assert_eq!(total, 1, "`_` 应按字面匹配，不得命中任意单字符");
    assert_eq!(hits[0].summary, "代号a_b");
}

/// 分页：total 为分页前总数，offset / limit 按稳定排序切片。
#[tokio::test]
async fn keyword_search_paginates_with_total() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    setup_fixture(&pool, "char-0001").await;
    for i in 0..5_i64 {
        seed_fact(&pool, "char-0001", &format!("话题{i}"), "", 1_000 + i * 10).await;
    }

    let (hits, total) = keyword_search(&pool, "话题", None, 2, 1)
        .await
        .expect("分页搜索应成功");
    assert_eq!(total, 5, "total 为分页前总数");
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].summary, "话题3", "时间倒序后跳过最新一条");
    assert_eq!(hits[1].summary, "话题2");
}

/// 事实补充只返回 fact 来源（不混入 L1 / L2），且同样应用 persona 过滤。
#[tokio::test]
async fn keyword_fact_hits_only_returns_facts() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    let sid = setup_fixture(&pool, "char-0001").await;
    seed_l1(&pool, sid, "char-0001", "一起去爬山", "", 3_000).await;
    seed_event(&pool, "char-0001", "爬山计划", "", "", 2_000).await;
    seed_fact(&pool, "char-0001", "喜欢爬山", "", 1_000).await;

    let hits = keyword_fact_hits(&pool, "爬山", Some("char-0001"), 10, 0)
        .await
        .expect("事实补充查询应成功");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].kind, "fact");
    assert_eq!(hits[0].summary, "喜欢爬山");

    let empty = keyword_fact_hits(&pool, "爬山", Some("char-9999"), 10, 0)
        .await
        .expect("人格隔离查询应成功");
    assert!(empty.is_empty());
}

/// 知识搜索只命中 active 事实：失效版本不进入搜索结果。
#[tokio::test]
async fn keyword_search_skips_inactive_facts() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    setup_fixture(&pool, "char-0001").await;
    let active = seed_fact(&pool, "char-0001", "喜欢爬山", "", 2_000).await;
    let superseded = seed_fact(&pool, "char-0001", "曾经喜欢爬山", "", 1_000).await;
    sqlx::query("UPDATE persona_facts SET status = 'superseded' WHERE id = ?")
        .bind(superseded)
        .execute(&pool)
        .await
        .expect("更新事实状态应成功");

    let (hits, total) = keyword_search(&pool, "爬山", None, 20, 0)
        .await
        .expect("全库关键词搜索应成功");
    assert_eq!(total, 1, "失效事实不进入搜索结果");
    assert_eq!(hits[0].id, active.to_string());

    let hits = keyword_fact_hits(&pool, "爬山", None, 10, 0)
        .await
        .expect("事实补充查询应成功");
    assert_eq!(hits.len(), 1, "事实补充同样只取 active");
    assert_eq!(hits[0].id, active.to_string());
}

/// 事实命中计数与列表同口径：只计 active、应用 persona 过滤。
#[tokio::test]
async fn count_keyword_facts_matches_active_hits() {
    let pool = init_test_pool().await.expect("测试库初始化失败");
    setup_fixture(&pool, "char-0001").await;
    setup_fixture(&pool, "char-0002").await;
    let active = seed_fact(&pool, "char-0001", "喜欢爬山", "", 3_000).await;
    let superseded = seed_fact(&pool, "char-0001", "曾经喜欢爬山", "", 2_000).await;
    seed_fact(&pool, "char-0002", "也喜欢爬山", "", 1_000).await;
    sqlx::query("UPDATE persona_facts SET status = 'superseded' WHERE id = ?")
        .bind(superseded)
        .execute(&pool)
        .await
        .expect("更新事实状态应成功");

    assert_eq!(
        count_keyword_facts(&pool, "爬山", None)
            .await
            .expect("全库计数应成功"),
        2,
        "全库只计两条 active"
    );
    assert_eq!(
        count_keyword_facts(&pool, "爬山", Some("char-0001"))
            .await
            .expect("人格计数应成功"),
        1
    );
    let hits = keyword_fact_hits(&pool, "爬山", Some("char-0001"), 10, 0)
        .await
        .expect("事实补充查询应成功");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, active.to_string());
}

/// 事实字段键为未知值时保留原文（防御历史脏数据）。
#[test]
fn fact_field_label_keeps_unknown_key() {
    assert_eq!(fact_field_label("interests"), "兴趣爱好");
    assert_eq!(fact_field_label("legacy_key"), "legacy_key");
}
