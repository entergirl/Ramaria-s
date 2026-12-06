//! crates/ramaria-eval/src/l2_rerun/tests.rs - L2 重跑取证用例
//!
//! 设计特点:
//! - 纯函数覆盖差值、零产量恢复与 confidence 切分
//! - 产物渲染用固定夹具，断言三列表与空值口径
//! - 重置与计数用真实迁移库验证，不装配引擎、不调模型

use std::path::PathBuf;

use sqlx::SqlitePool;

use super::report::{
    BatchingReport, CascadeCounts, L2After, L2Before, L2RerunConditions, L2RerunReport,
    ZeroYieldChange,
};
use super::stats::{
    ConfidenceSplit, L2Counts, L2Delta, load_counts, load_event_relations, load_personality_traits,
    split_confidence,
};
use super::{
    L2_RERUN_KIND, L2_RERUN_SCHEMA_VERSION, chunk_plan, group_by_session, reset_l2_state,
    set_l1_absorbed_all,
};

// =========================================================
// 夹具
// =========================================================

/// 计数夹具。
fn counts(l1_total: i64, l1_absorbed: i64, events: i64, event_sources: i64) -> L2Counts {
    L2Counts {
        l1_total,
        l1_absorbed,
        l1_zero_yield: l1_total - l1_absorbed,
        events,
        event_sources,
    }
}

/// 固定产物夹具。
fn sample_report() -> L2RerunReport {
    let before = counts(365, 316, 652, 1484);
    let after = counts(365, 349, 41, 120);
    L2RerunReport {
        kind: L2_RERUN_KIND.to_string(),
        schema_version: L2_RERUN_SCHEMA_VERSION,
        generated_at: "2026-12-06T00:00:00+00:00".to_string(),
        label: "u1-y1".to_string(),
        conditions: L2RerunConditions {
            app_version: "3.2.0".to_string(),
            os: "windows".to_string(),
            config_sha256: None,
            work_db_mode: "checksum_patch".to_string(),
            model_category: "云端模型".to_string(),
            persona_sha8: "abc12345".to_string(),
            started_at: "2026-12-06T00:00:00+00:00".to_string(),
            finished_at: "2026-12-06T01:00:00+00:00".to_string(),
            source_schema_version: Some(5),
        },
        before: L2Before {
            counts: before,
            personality_traits: 26,
            event_relations: 461,
        },
        after: L2After {
            counts: after,
            event_relations: 22,
        },
        delta: L2Delta::between(&before, &after),
        zero_yield: ZeroYieldChange::between(&before, &after),
        confidence: ConfidenceSplit {
            threshold: 0.59,
            ge_threshold: 30,
            lt_threshold: 11,
        },
        cascade: CascadeCounts {
            l1_consumed: 33,
            l2_events: 41,
            l3_traits: 0,
        },
        batching: BatchingReport {
            mode: "session".to_string(),
            batch_size: None,
            batches: 2,
            max_batch_l1: 20,
            per_batch_events: vec![25, 16],
        },
        notes: vec!["画像未重算，不参与本次证据".to_string()],
        dir: PathBuf::from("out/u1-y1"),
    }
}

/// 写入两个人格与一份最小 L2 状态。
async fn seed(pool: &SqlitePool) {
    for (uid, seq) in [("p1", 1_i64), ("p2", 2_i64)] {
        sqlx::query(
            "INSERT INTO personas (uid, name, kind, seq, source, created_at, updated_at) \
             VALUES (?1, ?1, 'char', ?2, 'local', 0, 0)",
        )
        .bind(uid)
        .bind(seq)
        .execute(pool)
        .await
        .expect("人格夹具应可写");
    }

    sqlx::query("INSERT INTO sessions (id, started_at) VALUES ('s1', 0)")
        .execute(pool)
        .await
        .expect("会话夹具应可写");

    for (id, persona, absorbed) in [("l1-a", "p1", 1_i64), ("l1-b", "p1", 0), ("l1-c", "p2", 1)] {
        sqlx::query(
            "INSERT INTO memory_l1 (id, session_id, summary, created_at, persona_uid, absorbed) \
             VALUES (?1, 's1', 's', 0, ?2, ?3)",
        )
        .bind(id)
        .bind(persona)
        .bind(absorbed)
        .execute(pool)
        .await
        .expect("L1 夹具应可写");
    }

    let event_p1 = insert_event(pool, "p1", 0.8).await;
    let event_p2 = insert_event(pool, "p2", 0.4).await;

    for (event, l1, weight) in [(event_p1, "l1-a", 1.0_f64), (event_p2, "l1-c", 1.0)] {
        sqlx::query("INSERT INTO event_sources (event_id, l1_id, weight) VALUES (?1, ?2, ?3)")
            .bind(event)
            .bind(l1)
            .bind(weight)
            .execute(pool)
            .await
            .expect("事件来源夹具应可写");
    }

    sqlx::query(
        "INSERT INTO event_relations (from_id, to_id, kind, weight, created_at) \
         VALUES (?1, ?2, 'RelatedTo', 0.5, 0)",
    )
    .bind(event_p1)
    .bind(event_p2)
    .execute(pool)
    .await
    .expect("事件关系夹具应可写");

    let trait_id = insert_trait(pool, "p1").await;
    sqlx::query(
        "INSERT INTO trait_evidence (trait_id, event_id, direction, score, created_at) \
         VALUES (?1, ?2, 'support', 0.7, 0)",
    )
    .bind(trait_id)
    .bind(event_p1)
    .execute(pool)
    .await
    .expect("标签证据夹具应可写");

    for persona in ["p1", "p2"] {
        sqlx::query(
            "INSERT INTO l2_cluster_fingerprints (persona_uid, fingerprint) VALUES (?1, 'fp')",
        )
        .bind(persona)
        .execute(pool)
        .await
        .expect("指纹夹具应可写");
    }
}

/// 写一条事件并返回自增 id。
async fn insert_event(pool: &SqlitePool, persona: &str, confidence: f64) -> i64 {
    let result = sqlx::query(
        "INSERT INTO memory_events \
         (persona_uid, title, summary, start, \"end\", confidence, created_at) \
         VALUES (?1, 't', 's', 0, 1, ?2, 0)",
    )
    .bind(persona)
    .bind(confidence)
    .execute(pool)
    .await
    .expect("事件夹具应可写");
    result.last_insert_rowid()
}

/// 写一条画像标签并返回自增 id。
async fn insert_trait(pool: &SqlitePool, persona: &str) -> i64 {
    let result = sqlx::query(
        "INSERT INTO personality_traits \
         (persona_uid, layer, trait, meaning, source, created_at, updated_at) \
         VALUES (?1, 'base', '温和', 'm', 'manual', 0, 0)",
    )
    .bind(persona)
    .execute(pool)
    .await
    .expect("画像标签夹具应可写");
    result.last_insert_rowid()
}

/// 单表计数。
async fn count(pool: &SqlitePool, table: &str) -> i64 {
    sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
        .fetch_one(pool)
        .await
        .expect("计数应成功")
}

// =========================================================
// 纯函数
// =========================================================

/// 差值逐项为 after - before，零产量恢复为 before - after。
#[test]
fn delta_and_recovery_are_directional() {
    let before = counts(10, 4, 8, 12);
    let after = counts(10, 7, 5, 9);
    let delta = L2Delta::between(&before, &after);
    assert_eq!(delta.l1_total, 0);
    assert_eq!(delta.l1_absorbed, 3);
    assert_eq!(delta.l1_zero_yield, -3);
    assert_eq!(delta.events, -3);
    assert_eq!(delta.event_sources, -3);

    let recovery = ZeroYieldChange::between(&before, &after);
    assert_eq!(recovery.before_zero_yield, 6);
    assert_eq!(recovery.after_zero_yield, 3);
    assert_eq!(recovery.recovered, 3);
}

/// confidence 按门槛切分，等于门槛计入不低于一侧。
#[test]
fn confidence_split_respects_threshold() {
    let split = split_confidence(&[0.59, 0.58, 0.9, 0.1], 0.59);
    assert_eq!(split.ge_threshold, 2);
    assert_eq!(split.lt_threshold, 2);
    assert_eq!(split.threshold, 0.59);

    let empty = split_confidence(&[], 0.59);
    assert_eq!(empty.ge_threshold, 0);
    assert_eq!(empty.lt_threshold, 0);
}

/// 批数与最大批大小按窗口计算，空集合为零。
#[test]
fn chunk_plan_counts_windows() {
    assert_eq!(chunk_plan(365, 20), (19, 20));
    assert_eq!(chunk_plan(20, 20), (1, 20));
    assert_eq!(chunk_plan(5, 20), (1, 5));
    assert_eq!(chunk_plan(0, 20), (0, 0));
    assert_eq!(chunk_plan(10, 0), (0, 0));
}

/// 会话分组保持组内顺序，组间按首次出现（最早发生）排序。
#[test]
fn group_by_session_keeps_first_seen_order() {
    let rows = vec![
        ("s2".to_string(), "a1".to_string()),
        ("s1".to_string(), "b1".to_string()),
        ("s2".to_string(), "a2".to_string()),
        ("s1".to_string(), "b2".to_string()),
    ];
    let groups = group_by_session(rows);
    assert_eq!(groups, vec![vec!["a1", "a2"], vec!["b1", "b2"]]);

    assert!(group_by_session(Vec::new()).is_empty());
}

// =========================================================
// 产物渲染
// =========================================================

/// JSON 保持三列计数结构，空值留 null，不含人格 uid 原文。
#[test]
fn json_keeps_counts_and_null() {
    let value: serde_json::Value =
        serde_json::from_str(&sample_report().to_json()).expect("JSON 应可解析");
    assert_eq!(value["kind"], L2_RERUN_KIND);
    assert_eq!(value["schema_version"], L2_RERUN_SCHEMA_VERSION);
    assert!(value["conditions"]["config_sha256"].is_null());
    assert_eq!(value["before"]["counts"]["events"], 652);
    assert_eq!(value["after"]["counts"]["events"], 41);
    assert_eq!(value["delta"]["events"], -611);
    assert_eq!(value["zero_yield"]["recovered"], 33);
    assert_eq!(value["conditions"]["persona_sha8"], "abc12345");
    assert_eq!(value["batching"]["mode"], "session");
    assert!(value["batching"]["batch_size"].is_null());
    assert_eq!(value["batching"]["batches"], 2);
    assert_eq!(value["batching"]["max_batch_l1"], 20);
    assert_eq!(value["batching"]["per_batch_events"][0], 25);
    assert!(value.get("dir").is_none(), "产物目录不应序列化");
    assert!(value.get("label").is_none(), "档位名不应序列化");
}

/// Markdown 含三列表、空值写“未取证”、不出现 N/A。
#[test]
fn markdown_renders_three_columns() {
    let text = sample_report().to_markdown();
    assert!(text.contains("| 项 | before | after | delta |"));
    assert!(text.contains("| memory_events | 652 | 41 | -611 |"));
    assert!(text.contains("| config_sha256 | 未取证 |"));
    assert!(text.contains("| recovered | 33 |"));
    assert!(text.contains("| >= 0.59 | 30 |"));
    assert!(text.contains("| mode | session |"));
    assert!(text.contains("| batch_size | 未取证 |"));
    assert!(text.contains("| batches | 2 |"));
    assert!(text.contains("| max_batch_l1 | 20 |"));
    assert!(text.contains("| per_batch_events | 25 / 16 |"));
    assert!(!text.contains("N/A"), "不得使用 N/A");
}

/// 摘要只列前后事件数、零产量变化与产物目录。
#[test]
fn summary_lists_key_numbers() {
    let summary = sample_report().summary();
    assert!(summary.contains("l2-rerun u1-y1:"));
    assert!(summary.contains("events before=652 after=41"));
    assert!(summary.contains("recovered=33"));
    assert!(summary.contains("mode=session batches=2 max_batch_l1=20 events_total=41"));
    assert!(summary.contains("out/u1-y1"));
}

// =========================================================
// 真实迁移库
// =========================================================

/// 计数按人格过滤，零产量由未吸收数得出。
#[tokio::test]
async fn counts_scope_by_persona() {
    let temp = ramaria_testkit::db().await;
    seed(temp.pool()).await;

    let p1 = load_counts(temp.pool(), "p1").await.expect("计数应成功");
    assert_eq!(p1.l1_total, 2);
    assert_eq!(p1.l1_absorbed, 1);
    assert_eq!(p1.l1_zero_yield, 1);
    assert_eq!(p1.events, 1);
    assert_eq!(p1.event_sources, 1);

    assert_eq!(
        load_personality_traits(temp.pool(), "p1")
            .await
            .expect("统计应成功"),
        1
    );
    // 跨人格的关系只计一次：p1 的事件作为 from_id 的那条。
    assert_eq!(
        load_event_relations(temp.pool(), "p1")
            .await
            .expect("统计应成功"),
        1
    );

    temp.close().await;
}

/// 全量置位只改目标人格，可用于分批前把批次外 L1 先视为已吸收。
#[tokio::test]
async fn absorb_all_targets_persona() {
    let temp = ramaria_testkit::db().await;
    let pool = temp.pool();
    seed(pool).await;

    set_l1_absorbed_all(pool, "p1", true)
        .await
        .expect("置位应成功");
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM memory_l1 WHERE persona_uid = 'p1' AND absorbed = 1"
        )
        .fetch_one(pool)
        .await
        .expect("统计应成功"),
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM memory_l1 WHERE persona_uid = 'p2' AND absorbed = 1"
        )
        .fetch_one(pool)
        .await
        .expect("统计应成功"),
        1,
        "另一人格不受影响"
    );

    set_l1_absorbed_all(pool, "p1", false)
        .await
        .expect("复位应成功");
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM memory_l1 WHERE persona_uid = 'p1' AND absorbed = 0"
        )
        .fetch_one(pool)
        .await
        .expect("统计应成功"),
        2
    );

    temp.close().await;
}

/// 重置只清目标人格的 L2 状态：事件链清空、L1 吸收位归零、画像标签保留。
#[tokio::test]
async fn reset_clears_target_persona_only() {
    let temp = ramaria_testkit::db().await;
    let pool = temp.pool();
    seed(pool).await;

    reset_l2_state(pool, "p1").await.expect("重置应成功");

    // 目标人格：事件链与指纹清空，L1 吸收位归零。
    let p1_events: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_events WHERE persona_uid = 'p1'")
            .fetch_one(pool)
            .await
            .expect("统计应成功");
    assert_eq!(p1_events, 0);
    let p1_absorbed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_l1 WHERE persona_uid = 'p1' AND absorbed = 1",
    )
    .fetch_one(pool)
    .await
    .expect("统计应成功");
    assert_eq!(p1_absorbed, 0);
    assert_eq!(count(pool, "trait_evidence").await, 0, "证据应清空");
    assert_eq!(count(pool, "event_sources").await, 1, "只剩另一人格的来源");
    assert_eq!(count(pool, "event_relations").await, 0, "关系应清空");
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM l2_cluster_fingerprints WHERE persona_uid = 'p1'"
        )
        .fetch_one(pool)
        .await
        .expect("统计应成功"),
        0,
        "目标人格指纹应清空"
    );
    assert_eq!(count(pool, "personality_traits").await, 1, "画像标签保留");

    // 另一人格：L2 状态不被触碰。
    let p2_events: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_events WHERE persona_uid = 'p2'")
            .fetch_one(pool)
            .await
            .expect("统计应成功");
    assert_eq!(p2_events, 1);
    let p2_absorbed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_l1 WHERE persona_uid = 'p2' AND absorbed = 1",
    )
    .fetch_one(pool)
    .await
    .expect("统计应成功");
    assert_eq!(p2_absorbed, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM l2_cluster_fingerprints WHERE persona_uid = 'p2'"
        )
        .fetch_one(pool)
        .await
        .expect("统计应成功"),
        1,
        "另一人格指纹保留"
    );

    temp.close().await;
}
