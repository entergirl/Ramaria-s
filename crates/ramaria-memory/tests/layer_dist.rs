//! crates/ramaria-memory/tests/layer_dist.rs - 分层准入分布诊断
//!
//! 设计特点:
//! - 只读打开基线工作库，对每个人格执行 Phase A 统计并打印分类级数值。
//! - 输出每个分类的 event_count / n_eff / valence_mean / valence_std / group_weight。
//! - 汇总全部样本 n_eff 的 min / P25 / P50 / P75 / max，供分层门槛校准取值。
//! - `#[ignore]` 标记：需要显式 `--ignored` 运行，不进入 CI 常规门禁。
//! - 库路径由 `RAMARIA_DIAG_DB` / `RAMARIA_DIAG_DB_U10` 覆盖，缺省用 LifeBench 基线。

use std::path::Path;
use std::time::Duration;

use ramaria_core::traits::StoreCrud;
use ramaria_memory::inference::{StatsConfig, StatsSummary, run_phase_a_stats};
use ramaria_storage::SqliteStorage;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

const DEFAULT_U1_DB: &str = "f:/Ramaria-s/main/.eval/baselines/lifebench-2.0-zh/u1-y1/ramaria.db";
const DEFAULT_U10_DB: &str = "f:/Ramaria-s/main/.eval/baselines/lifebench-2.0-zh/u10-y1/ramaria.db";

// =========================================================
// 库读取
// =========================================================

fn db_path(env_key: &str, fallback: &str) -> String {
    std::env::var(env_key).unwrap_or_else(|_| fallback.to_string())
}

/// 只读打开工作库，对每个人格执行 Phase A 统计。
///
/// 返回:
/// - `(persona_uid, StatsSummary)` 列表；无事件的 persona 跳过。
async fn load_summaries(path: &str) -> Vec<(String, StatsSummary)> {
    assert!(
        Path::new(path).is_file(),
        "诊断库不存在: {path}（可用环境变量覆盖）"
    );

    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .busy_timeout(Duration::from_secs(5));
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("以只读方式打开诊断库失败");
    let storage = SqliteStorage::new(pool);

    let personas = storage.list_personas().await.expect("读取人格列表失败");
    let mut out = Vec::new();
    for persona in personas {
        let events = storage
            .list_events_by_persona(&persona.uid, 0, 1_000_000)
            .await
            .expect("读取人格事件失败");
        if events.is_empty() {
            continue;
        }
        let summary = run_phase_a_stats(&events, &StatsConfig::default());
        out.push((persona.uid, summary));
    }
    out
}

// =========================================================
// 分布输出
// =========================================================

/// 打印单个库的全部分类行，并把 n_eff 追加到汇总样本。
fn print_summaries(
    label: &str,
    path: &str,
    summaries: &[(String, StatsSummary)],
    samples: &mut Vec<f64>,
) {
    println!("\n== {label} ==\n{path}");
    for (uid, summary) in summaries {
        println!(
            "-- persona {uid}: events={} categories={} --",
            summary.total_events_in, summary.category_count
        );
        println!("category\tevent_count\tn_eff\tvalence_mean\tvalence_std\tgroup_weight");
        for cat in &summary.categories {
            println!(
                "{}\t{}\t{:.4}\t{:.4}\t{:.4}\t{:.4}",
                cat.category,
                cat.event_count,
                cat.n_eff,
                cat.valence_mean,
                cat.valence_std,
                cat.group_weight
            );
            samples.push(cat.n_eff);
        }
    }
}

/// 按最近秩取分位数（升序样本，越界返回 None）。
fn percentile(sorted: &[f64], p: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted.get(idx).copied()
}

fn print_quantiles(samples: &[f64]) {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let min = sorted.first().copied().unwrap_or(0.0);
    let max = sorted.last().copied().unwrap_or(0.0);
    let p25 = percentile(&sorted, 0.25).unwrap_or(0.0);
    let p50 = percentile(&sorted, 0.50).unwrap_or(0.0);
    let p75 = percentile(&sorted, 0.75).unwrap_or(0.0);
    let min_positive = sorted.iter().copied().find(|v| *v > 0.0).unwrap_or(0.0);
    println!("\n== n_eff 汇总（{n} 个分类）==", n = sorted.len());
    println!("min={min:.4}\tP25={p25:.4}\tP50={p50:.4}\tP75={p75:.4}\tmax={max:.4}");
    println!("min_positive={min_positive:.6}");
}

// =========================================================
// 诊断入口
// =========================================================

/// 打印两档基线工作库的分类级 n_eff 分布。
///
/// 手动运行:
/// `cargo test -p ramaria-memory --test layer_dist -- --ignored --nocapture`
#[tokio::test]
#[ignore = "诊断测试：需要基线工作库，手动 --ignored 运行"]
async fn print_layer_distribution() {
    let u1_path = db_path("RAMARIA_DIAG_DB", DEFAULT_U1_DB);
    let u10_path = db_path("RAMARIA_DIAG_DB_U10", DEFAULT_U10_DB);

    let mut samples = Vec::new();
    let u1 = load_summaries(&u1_path).await;
    print_summaries("u1-y1", &u1_path, &u1, &mut samples);
    let u10 = load_summaries(&u10_path).await;
    print_summaries("u10-y1", &u10_path, &u10, &mut samples);
    print_quantiles(&samples);
}
