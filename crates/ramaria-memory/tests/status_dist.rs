//! crates/ramaria-memory/tests/status_dist.rs - 置信度下限判定的状态分布对照
//!
//! 设计特点:
//! - 只读打开基线工作库，按人格读取全部状态的性格标签，不写库。
//! - 输出判定前后的 active / candidate / deprecated 计数与置信度分位。
//! - 输出判定前后各 layer × status 的交叉计数。
//! - 判定口径与实际收敛一致：Manual 来源不参与，active/candidate 两态互换。
//! - `#[ignore]` 标记：需要显式 `--ignored` 运行，不进入 CI 常规门禁。
//! - 库路径由 `RAMARIA_DIAG_DB` / `RAMARIA_DIAG_DB_U10` 覆盖，缺省用 LifeBench 基线。

use std::path::Path;
use std::time::Duration;

use ramaria_core::traits::StoreCrud;
use ramaria_core::types::{PersonalityTrait, TraitSource, TraitStatus};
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

/// 只读打开工作库，读取每个人格的全部性格标签。
async fn load_traits(path: &str) -> Vec<(String, Vec<PersonalityTrait>)> {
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
        let traits = storage
            .list_traits_by_persona_all_statuses(&persona.uid)
            .await
            .expect("读取人格性格标签失败");
        if traits.is_empty() {
            continue;
        }
        out.push((persona.uid, traits));
    }
    out
}

// =========================================================
// 判定与统计
// =========================================================

/// 判定后的状态：只收敛 active / candidate 两态，Manual 保持原状态。
fn floor_status(row: &PersonalityTrait) -> TraitStatus {
    if !matches!(row.status, TraitStatus::Active | TraitStatus::Candidate)
        || row.source == TraitSource::Manual
    {
        return row.status;
    }
    if row.confidence < ramaria_memory::MIN_TRAIT_CONFIDENCE {
        TraitStatus::Candidate
    } else {
        TraitStatus::Active
    }
}

/// 按置信度投影：不看既有状态标记，只按下限决定两态（展示收敛口径的作用面）。
fn projected_status(row: &PersonalityTrait) -> TraitStatus {
    if row.source == TraitSource::Manual {
        return row.status;
    }
    if row.confidence < ramaria_memory::MIN_TRAIT_CONFIDENCE {
        TraitStatus::Candidate
    } else {
        TraitStatus::Active
    }
}

/// 统计三态计数（active / candidate / deprecated）。
fn count_status(rows: impl Iterator<Item = TraitStatus>) -> (usize, usize, usize) {
    let mut active = 0;
    let mut candidate = 0;
    let mut deprecated = 0;
    for status in rows {
        match status {
            TraitStatus::Active => active += 1,
            TraitStatus::Candidate => candidate += 1,
            TraitStatus::Deprecated => deprecated += 1,
            _ => {}
        }
    }
    (active, candidate, deprecated)
}

/// 按最近秩取分位数（升序样本，越界返回 None）。
fn percentile(sorted: &[f64], p: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted.get(idx).copied()
}

fn print_quantiles(label: &str, samples: &[f64]) {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let min = sorted.first().copied().unwrap_or(0.0);
    let max = sorted.last().copied().unwrap_or(0.0);
    let p10 = percentile(&sorted, 0.10).unwrap_or(0.0);
    let p25 = percentile(&sorted, 0.25).unwrap_or(0.0);
    let p50 = percentile(&sorted, 0.50).unwrap_or(0.0);
    let p75 = percentile(&sorted, 0.75).unwrap_or(0.0);
    println!(
        "{label}\tn={}\tmin={min:.4}\tP10={p10:.4}\tP25={p25:.4}\tP50={p50:.4}\tP75={p75:.4}\tmax={max:.4}",
        sorted.len()
    );
}

/// layer × status 交叉计数（层按 base / primary / accent 固定输出）。
fn print_layer_matrix(label: &str, rows: &[(TraitStatus, &'static str)], after: bool) {
    println!("\n== {label} ==");
    println!("layer\tactive\tcandidate\tdeprecated\thistorical");
    for layer in ["base", "primary", "accent"] {
        let mut counts = [0usize; 4];
        for (status, row_layer) in rows {
            if *row_layer != layer {
                continue;
            }
            let idx = match status {
                TraitStatus::Active => 0,
                TraitStatus::Candidate => 1,
                TraitStatus::Deprecated => 2,
                _ => 3,
            };
            counts[idx] += 1;
        }
        println!(
            "{layer}\t{}\t{}\t{}\t{}",
            counts[0], counts[1], counts[2], counts[3]
        );
    }
    if after {
        println!("（列为判定后的预测状态）");
    }
}

/// 打印单个库的判定前后计数、置信度分位与分层交叉表。
fn print_library(label: &str, path: &str, personas: &[(String, Vec<PersonalityTrait>)]) {
    println!("\n===== {label} =====\n{path}");

    let before_rows: Vec<&PersonalityTrait> =
        personas.iter().flat_map(|(_, rows)| rows.iter()).collect();
    let before = count_status(before_rows.iter().map(|row| row.status));
    let after = count_status(before_rows.iter().map(|row| floor_status(row)));
    println!(
        "traits={}\tactive\tcandidate\tdeprecated",
        before_rows.len()
    );
    println!("判定前\t{}\t{}\t{}", before.0, before.1, before.2);
    println!("判定后\t{}\t{}\t{}", after.0, after.1, after.2);

    let active_conf: Vec<f64> = before_rows
        .iter()
        .filter(|row| matches!(row.status, TraitStatus::Active | TraitStatus::Candidate))
        .map(|row| row.confidence)
        .collect();
    print_quantiles("置信度（active+candidate）", &active_conf);
    let all_conf: Vec<f64> = before_rows.iter().map(|row| row.confidence).collect();
    print_quantiles("置信度（全部条目）", &all_conf);

    let projected = count_status(before_rows.iter().map(|row| projected_status(row)));
    println!(
        "按置信度投影（不看既有标记）\t{}\t{}\t{}",
        projected.0, projected.1, projected.2
    );

    let demoted: Vec<f64> = before_rows
        .iter()
        .filter(|row| {
            row.status == TraitStatus::Active && floor_status(row) == TraitStatus::Candidate
        })
        .map(|row| row.confidence)
        .collect();
    print_quantiles("降为候选的置信度", &demoted);
    let promoted: Vec<f64> = before_rows
        .iter()
        .filter(|row| {
            row.status == TraitStatus::Candidate && floor_status(row) == TraitStatus::Active
        })
        .map(|row| row.confidence)
        .collect();
    print_quantiles("回升为生效的置信度", &promoted);

    let before_matrix: Vec<(TraitStatus, &'static str)> = before_rows
        .iter()
        .map(|row| (row.status, row.layer.as_str()))
        .collect();
    let after_matrix: Vec<(TraitStatus, &'static str)> = before_rows
        .iter()
        .map(|row| (floor_status(row), row.layer.as_str()))
        .collect();
    print_layer_matrix(
        &format!("{label} 判定前 layer × status"),
        &before_matrix,
        false,
    );
    print_layer_matrix(
        &format!("{label} 判定后 layer × status"),
        &after_matrix,
        true,
    );
}

// =========================================================
// 诊断入口
// =========================================================

/// 打印两档基线工作库的置信度下限判定前后分布。
///
/// 手动运行:
/// `cargo test -p ramaria-memory --test status_dist -- --ignored --nocapture`
#[tokio::test]
#[ignore = "诊断测试：需要基线工作库，手动 --ignored 运行"]
async fn print_status_distribution() {
    println!(
        "MIN_TRAIT_CONFIDENCE = {:.4}",
        ramaria_memory::MIN_TRAIT_CONFIDENCE
    );

    let u1_path = db_path("RAMARIA_DIAG_DB", DEFAULT_U1_DB);
    let u10_path = db_path("RAMARIA_DIAG_DB_U10", DEFAULT_U10_DB);

    let u1 = load_traits(&u1_path).await;
    print_library("u1-y1", &u1_path, &u1);
    let u10 = load_traits(&u10_path).await;
    print_library("u10-y1", &u10_path, &u10);

    let all: Vec<&PersonalityTrait> = u1
        .iter()
        .chain(u10.iter())
        .flat_map(|(_, rows)| rows.iter())
        .collect();
    let before = count_status(all.iter().map(|row| row.status));
    let after = count_status(all.iter().map(|row| floor_status(row)));
    println!("\n===== u1-y1 + u10-y1 合计 =====");
    println!("判定前\t{}\t{}\t{}", before.0, before.1, before.2);
    println!("判定后\t{}\t{}\t{}", after.0, after.1, after.2);
    let projected = count_status(all.iter().map(|row| projected_status(row)));
    println!(
        "按置信度投影（不看既有标记）\t{}\t{}\t{}",
        projected.0, projected.1, projected.2
    );
    let conf: Vec<f64> = all
        .iter()
        .filter(|row| matches!(row.status, TraitStatus::Active | TraitStatus::Candidate))
        .map(|row| row.confidence)
        .collect();
    print_quantiles("置信度（active+candidate）", &conf);
    let all_conf: Vec<f64> = all.iter().map(|row| row.confidence).collect();
    print_quantiles("置信度（全部条目）", &all_conf);
}
