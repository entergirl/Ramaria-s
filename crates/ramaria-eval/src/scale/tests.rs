//! crates/ramaria-eval/src/scale/tests.rs - 规模测量用例
//!
//! 设计特点:
//! - 只测纯函数与真实迁移库的只读统计，不装配引擎、不跑召回
//! - 产物渲染用固定夹具，断言空值口径与字段名
//! - 目标解析使用独占临时目录，避免并发用例互相覆盖

use std::path::PathBuf;

use ramaria_core::error::RamariaError;

use super::probe::{first_persona, load_counts, load_vector_stats, open_readonly};
use super::work::{WorkDbMode, prepare_work, resolve_config, resolve_target};
use super::{
    DEFAULT_QUERIES, SCALE_KIND, SCALE_SCHEMA_VERSION, ScaleConditions, ScaleDbStats, ScaleMeasure,
    ScaleReport, ScaleTarget, ScaleVectorStats, WORK_CONFIG_FILE, WORK_DB_FILE, WORK_SOURCE_FILE,
    effective_queries, stats,
};

// =========================================================
// 夹具
// =========================================================

/// 固定测量夹具：RSS 全缺、冷跑两条、热跑两条。
fn sample_report() -> ScaleReport {
    ScaleReport {
        kind: SCALE_KIND.to_string(),
        schema_version: SCALE_SCHEMA_VERSION,
        generated_at: "2026-12-06T00:00:00+00:00".to_string(),
        conditions: ScaleConditions {
            app_version: "3.2.0".to_string(),
            os: "windows".to_string(),
            arch: "x86_64".to_string(),
            cpu_cores: Some(8),
            total_memory_bytes: None,
            cold_definition: "冷=新引擎".to_string(),
            warm_definition: "热=已加载".to_string(),
            config_sha256: None,
            config_override: false,
            refresh_interval_seconds: 0,
            injection_budget_enabled: false,
            memory_layer_budget_chars: 1600,
            decay_enabled: true,
            enable_vector: true,
            embedding_model_id_present: false,
            embedding_model_path_present: true,
            embedding_model_file: Some("model.safetensors".to_string()),
            embedding_dim_min: Some(512),
            embedding_dim_max: Some(512),
            source_schema_version: Some(5),
            work_db_mode: "checksum_patch".to_string(),
            work_db_normalized: false,
            work_db_checksum_patched: true,
            started_at: "2026-12-06T00:00:00+00:00".to_string(),
            query_count: 3,
        },
        target: ScaleTarget {
            label: "demo".to_string(),
            db: ScaleDbStats {
                bytes: 1024,
                sha256: "abc".to_string(),
                messages: 10,
                l1: 2,
                events: 1,
                utt: 3,
                vectors: 4,
                personas: 1,
            },
            vector: ScaleVectorStats {
                dim_min: Some(512),
                dim_max: Some(512),
                theory_bytes: 4 * 512 * 4,
            },
            measure: ScaleMeasure {
                open_ms: vec![12, 15],
                cold_first_recall_ms: vec![40, 38],
                rss_before_build: None,
                rss_peak_build: None,
                rss_after_build: None,
                index_build_ms: 120,
                post_build_first_recall_ms: 9,
                warm_recall_p50_ms: 7,
                warm_recall_p95_ms: 11,
                stamp_p50_ms: 1,
                stamp_p95_ms: 2,
                stamp_avg_us: 850,
            },
        },
        dir: PathBuf::from("out/demo"),
    }
}

/// 独占临时目录。
fn unique_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "ramaria-scale-{tag}-{}-{nanos}",
        std::process::id()
    ))
}

// =========================================================
// 分位数
// =========================================================

/// 最近秩：n=20 时 p95 取第 19 个样本（0 基 18）。
#[test]
fn percentile_uses_nearest_rank() {
    let values: Vec<u64> = (0..20).collect();
    assert_eq!(stats::percentile(&values, 0.95), Some(18));
    assert_eq!(stats::percentile(&values, 0.50), Some(9));
}

/// n=1 返回该值；空样本与非法分位返回 None。
#[test]
fn percentile_handles_single_and_empty() {
    assert_eq!(stats::percentile(&[42], 0.95), Some(42));
    assert_eq!(stats::percentile(&[], 0.95), None);
    assert_eq!(stats::percentile(&[1, 2], 0.0), None);
    assert_eq!(stats::percentile(&[1, 2], 1.1), None);
}

// =========================================================
// 选项与目标
// =========================================================

/// 查询为空时回落三条缺省查询。
#[test]
fn effective_queries_falls_back_to_defaults() {
    let queries = effective_queries(Vec::new());
    assert_eq!(queries.len(), DEFAULT_QUERIES.len());
    assert_eq!(queries[0], DEFAULT_QUERIES[0]);
}

/// 目录目标取目录名，库与配置落在目录内。
#[test]
fn resolve_target_reads_directory() {
    let dir = unique_dir("dir");
    let baseline = dir.join("u10-y1");
    std::fs::create_dir_all(&baseline).expect("创建临时目录应成功");
    std::fs::write(baseline.join(WORK_DB_FILE), b"db").expect("写夹具库应成功");

    let target = resolve_target(&baseline, None).expect("目录应解析成功");
    assert_eq!(target.label, "u10-y1");
    assert_eq!(target.db, baseline.join(WORK_DB_FILE));
    assert_eq!(target.config, baseline.join(WORK_CONFIG_FILE));

    std::fs::remove_dir_all(&dir).ok();
}

/// 文件目标取文件名去扩展名，配置取同目录。
#[test]
fn resolve_target_reads_file_stem() {
    let dir = unique_dir("file");
    std::fs::create_dir_all(&dir).expect("创建临时目录应成功");
    let db = dir.join("custom.db");
    std::fs::write(&db, b"db").expect("写夹具库应成功");

    let target = resolve_target(&db, Some("label-x")).expect("文件应解析成功");
    assert_eq!(target.label, "label-x");
    assert_eq!(target.db, db);
    assert_eq!(target.config, dir.join(WORK_CONFIG_FILE));

    std::fs::remove_dir_all(&dir).ok();
}

/// 目标库缺失时在装配前报 Validation。
#[test]
fn resolve_target_rejects_missing_db() {
    let dir = unique_dir("missing");
    std::fs::create_dir_all(&dir).expect("创建临时目录应成功");
    let error = resolve_target(&dir, None).expect_err("缺库应报错");
    assert!(matches!(&error, RamariaError::Validation { .. }));
    std::fs::remove_dir_all(&dir).ok();
}

/// `--config` 生效时工作副本的 config.toml 内容来自覆盖文件；v5 源库只修补 checksum。
#[tokio::test]
async fn config_override_replaces_work_copy_with_checksum_patch() {
    let temp = ramaria_testkit::db().await;
    sqlx::query(
        "INSERT INTO personas (uid, name, kind, seq, source, created_at, updated_at) \
         VALUES ('p1', 'p1', 'char', 1, 'local', 0, 0)",
    )
    .execute(temp.pool())
    .await
    .expect("人格夹具应可写");

    let dir = unique_dir("config-override");
    std::fs::create_dir_all(&dir).expect("创建临时目录应成功");
    let override_config = dir.join("override.toml");
    std::fs::write(&override_config, b"override = 1\n").expect("写覆盖配置应成功");

    let work = dir.join("work");
    let copy = prepare_work(temp.path(), &override_config, &work, Some(5))
        .await
        .expect("工作副本应准备成功");
    assert_eq!(copy.mode, WorkDbMode::ChecksumPatch);
    assert_eq!(copy.db, work.join(WORK_DB_FILE));
    assert!(
        !work.join(WORK_SOURCE_FILE).exists(),
        "修补模式不保留源副本"
    );
    assert_eq!(
        std::fs::read_to_string(&copy.config).expect("读副本配置应成功"),
        "override = 1\n"
    );

    let pool = open_readonly(&copy.db).await.expect("副本应可读");
    let counts = load_counts(&pool).await.expect("副本统计应成功");
    assert_eq!(counts.personas, 1, "修补模式不改变数据行");
    pool.close().await;
    drop(pool);

    temp.close().await;
    std::fs::remove_dir_all(&dir).ok();
}

/// 源库 schema 不是当前版本时走逐表重建，数据行保持不变。
#[tokio::test]
async fn older_schema_uses_schema_rebuild() {
    let temp = ramaria_testkit::db().await;
    sqlx::query(
        "INSERT INTO personas (uid, name, kind, seq, source, created_at, updated_at) \
         VALUES ('p1', 'p1', 'char', 1, 'local', 0, 0)",
    )
    .execute(temp.pool())
    .await
    .expect("人格夹具应可写");
    sqlx::query("UPDATE schema_meta SET value = '4' WHERE key = 'schema_version'")
        .execute(temp.pool())
        .await
        .expect("改版本夹具应可写");

    let dir = unique_dir("schema-rebuild");
    let work = dir.join("work");
    let copy = prepare_work(
        temp.path(),
        &dir.join("missing-config.toml"),
        &work,
        Some(4),
    )
    .await
    .expect("工作副本应准备成功");
    assert_eq!(copy.mode, WorkDbMode::SchemaRebuild);
    assert!(
        !work.join(WORK_SOURCE_FILE).exists(),
        "重建完成后删除源副本"
    );

    let pool = open_readonly(&copy.db).await.expect("副本应可读");
    let counts = load_counts(&pool).await.expect("副本统计应成功");
    assert_eq!(counts.personas, 1, "重建模式保留数据行");
    pool.close().await;
    drop(pool);

    temp.close().await;
    std::fs::remove_dir_all(&dir).ok();
}

/// 迁移行数异常（非 1）时 checksum 修补失败，回退逐表重建。
#[tokio::test]
async fn checksum_row_anomaly_falls_back_to_rebuild() {
    let temp = ramaria_testkit::db().await;
    sqlx::query("DELETE FROM _sqlx_migrations")
        .execute(temp.pool())
        .await
        .expect("迁移行夹具应可删");
    sqlx::query(
        "INSERT INTO personas (uid, name, kind, seq, source, created_at, updated_at) \
         VALUES ('p1', 'p1', 'char', 1, 'local', 0, 0)",
    )
    .execute(temp.pool())
    .await
    .expect("人格夹具应可写");

    let dir = unique_dir("checksum-anomaly");
    let work = dir.join("work");
    let copy = prepare_work(
        temp.path(),
        &dir.join("missing-config.toml"),
        &work,
        Some(5),
    )
    .await
    .expect("工作副本应准备成功");
    assert_eq!(copy.mode, WorkDbMode::SchemaRebuild);

    let pool = open_readonly(&copy.db).await.expect("副本应可读");
    let counts = load_counts(&pool).await.expect("副本统计应成功");
    assert_eq!(counts.personas, 1, "回退重建保留数据行");
    pool.close().await;
    drop(pool);

    temp.close().await;
    std::fs::remove_dir_all(&dir).ok();
}

/// 覆盖路径缺失时报 Validation，文案只带文件名。
#[test]
fn config_override_rejects_missing_file() {
    let dir = unique_dir("config-missing");
    std::fs::create_dir_all(&dir).expect("创建临时目录应成功");
    let missing = dir.join("absent.toml");

    let error = resolve_config(&dir.join(WORK_CONFIG_FILE), Some(&missing))
        .expect_err("缺失覆盖文件应报错");
    assert!(matches!(&error, RamariaError::Validation { .. }));
    let text = error.to_string();
    assert!(text.contains("absent.toml"), "文案应含文件名，实际 {text}");
    assert!(
        !text.contains(&dir.to_string_lossy().to_string()),
        "文案不应回显目录绝对路径，实际 {text}"
    );

    std::fs::remove_dir_all(&dir).ok();
}

// =========================================================
// 只读统计
// =========================================================

/// 真实迁移库上统计行数、向量维度与首个 persona。
#[tokio::test]
async fn stats_read_real_schema() {
    let temp = ramaria_testkit::db().await;
    let pool = temp.pool();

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

    let session = "session-1";
    sqlx::query("INSERT INTO sessions (id, started_at) VALUES (?1, 0)")
        .bind(session)
        .execute(pool)
        .await
        .expect("会话夹具应可写");

    for id in ["msg-1", "msg-2"] {
        sqlx::query(
            "INSERT INTO messages (id, session_id, role, content, created_at, source) \
             VALUES (?1, ?2, 'user', 'x', 0, 'local')",
        )
        .bind(id)
        .bind(session)
        .execute(pool)
        .await
        .expect("消息夹具应可写");
    }

    sqlx::query(
        "INSERT INTO memory_l1 (id, session_id, summary, created_at, persona_uid) \
         VALUES ('l1-1', ?1, 's', 0, 'p1')",
    )
    .bind(session)
    .execute(pool)
    .await
    .expect("L1 夹具应可写");

    sqlx::query(
        "INSERT INTO memory_events (persona_uid, title, summary, start, \"end\", created_at) \
         VALUES ('p1', 't', 's', 0, 1, 0)",
    )
    .execute(pool)
    .await
    .expect("事件夹具应可写");

    sqlx::query(
        "INSERT INTO utt_blocks \
         (persona_uid, session_id, start_msg_id, end_msg_id, block_text, msg_count, time_span_ms, created_at) \
         VALUES ('p1', ?1, 'msg-1', 'msg-1', 'b', 1, 0, 0)",
    )
    .bind(session)
    .execute(pool)
    .await
    .expect("utt 夹具应可写");

    sqlx::query(
        "INSERT INTO memory_vectors (doc_type, doc_id, model, dim, vector, updated_at) \
         VALUES ('l1', 'l1-1', 'm', 512, ?1, 0)",
    )
    .bind(vec![0_u8; 512 * 4])
    .execute(pool)
    .await
    .expect("向量夹具应可写");

    let counts = load_counts(pool).await.expect("统计应成功");
    assert_eq!(counts.messages, 2);
    assert_eq!(counts.l1, 1);
    assert_eq!(counts.events, 1);
    assert_eq!(counts.utt, 1);
    assert_eq!(counts.vectors, 1);
    assert_eq!(counts.personas, 2);

    let vector = load_vector_stats(pool).await.expect("向量统计应成功");
    assert_eq!(vector.dim_min, Some(512));
    assert_eq!(vector.dim_max, Some(512));
    assert_eq!(vector.theory_bytes, 512 * 4);

    assert_eq!(
        first_persona(pool).await.expect("读人格应成功").as_deref(),
        Some("p1")
    );

    temp.close().await;
}

/// 无向量时维度记缺省、理论字节为 0。
#[tokio::test]
async fn vector_stats_empty_library() {
    let temp = ramaria_testkit::db().await;
    let vector = load_vector_stats(temp.pool()).await.expect("统计应成功");
    assert_eq!(vector.dim_min, None);
    assert_eq!(vector.dim_max, None);
    assert_eq!(vector.theory_bytes, 0);
    temp.close().await;
}

// =========================================================
// 产物渲染
// =========================================================

/// JSON 保持约定字段，缺项为 null。
#[test]
fn json_keeps_null_for_missing() {
    let value: serde_json::Value =
        serde_json::from_str(&sample_report().to_json()).expect("JSON 应可解析");
    assert_eq!(value["kind"], SCALE_KIND);
    assert_eq!(value["schema_version"], SCALE_SCHEMA_VERSION);
    assert!(value["target"]["measure"]["rss_peak_build"].is_null());
    assert_eq!(value["target"]["label"], "demo");
}

/// Markdown 缺项写“未取证”，不出现 N/A；表格含关键行。
#[test]
fn markdown_uses_unverified_marker() {
    let text = sample_report().to_markdown();
    assert!(text.contains("未取证"), "缺项应写未取证");
    assert!(!text.contains("N/A"), "不得使用 N/A");
    assert!(text.contains("| index_build_ms | 120 |"));
    assert!(text.contains("| cold_first_recall_ms | 40 / 38 |"));
    assert!(text.contains("| config_override | false |"));
    assert!(text.contains("| work_db_mode | checksum_patch |"));
    assert!(text.contains("| work_db_checksum_patched | true |"));
    assert!(text.contains("| stamp_avg_us | 850 |"));
}

/// 摘要包含档位、构建耗时、戳 p95 与产物目录。
#[test]
fn summary_lists_key_numbers() {
    let summary = sample_report().summary();
    assert!(summary.contains("scale demo:"));
    assert!(summary.contains("build=120ms"));
    assert!(summary.contains("stamp_p95=2ms"));
    assert!(summary.contains("out/demo"));
}
