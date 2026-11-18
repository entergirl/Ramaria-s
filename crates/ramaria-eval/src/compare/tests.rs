//! crates/ramaria-eval/src/compare/tests.rs - Ramaria 评测配对比较单元测试
//!
//! 设计特点:
//! - 纯函数覆盖统计量复用、四类缺项分类与 BH 校正
//! - 合成产物只写逐题判分，验证 JSON 可解析与 Markdown 列口径
//! - 条件池直接构造，统计断言与报告统计原语逐值对照

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::report::{RatioMap, Series, paired};

use super::*;

// =========================================================
// 夹具
// =========================================================
fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let dir = std::env::temp_dir().join(format!("ramaria-eval-compare-{tag}-{nanos}"));
    std::fs::create_dir_all(&dir).expect("临时目录应可创建");
    dir
}

fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

fn key(tier: &str, pipeline: &str, budget: u32) -> ConditionKey {
    (tier.to_string(), pipeline.to_string(), budget)
}

fn ratios(values: &[(&str, f64)]) -> RatioMap {
    values
        .iter()
        .map(|(question, value)| (question.to_string(), *value))
        .collect()
}

fn series(condition_id: &str, values: &[(&str, f64)]) -> Series {
    Series {
        condition_id: condition_id.to_string(),
        ratios: ratios(values),
    }
}

/// 写入一份只含逐题判分的运行产物。
fn write_scored(root: &Path, ratios: &[f64]) {
    let dir = root.join("score");
    std::fs::create_dir_all(&dir).expect("判分目录应可创建");
    let condition_id = "u10-y1/layered/1600/0";
    let mut body = String::new();
    for (index, ratio) in ratios.iter().enumerate() {
        let line = serde_json::json!({
            "question_id": format!("q{index:02}"),
            "condition_id": condition_id,
            "tier": "u10-y1",
            "pipeline": "layered",
            "budget_chars": 1600,
            "answer_model": "answer-model",
            "sample_key": "s1",
            "category": [0],
            "gold_count": 1,
            "retrieval": null,
            "credibility": {
                "ua_refusal_hint": null,
                "cd_score_points": 0,
                "ua_judge": null,
                "cd_judge": null,
                "judge_failed": false
            },
            "rubric": {
                "points": [],
                "score": ratio * 10.0,
                "max": 10.0,
                "ratio": ratio,
                "full_hit": false,
                "judge_failed": false
            },
            "persona": null,
            "notes": []
        });
        body.push_str(&serde_json::to_string(&line).expect("逐题判分应可序列化"));
        body.push('\n');
    }
    std::fs::write(dir.join("scored.jsonl"), body).expect("逐题判分应可写");
}

/// 12 题：8 题左高 0.2，4 题右高 0.1。
fn mixed_ratios() -> (Vec<f64>, Vec<f64>) {
    let mut left = vec![0.7; 8];
    left.extend(vec![0.3; 4]);
    let mut right = vec![0.5; 8];
    right.extend(vec![0.4; 4]);
    (left, right)
}

// =========================================================
// 条件比较
// =========================================================

/// 可比条件的统计量与报告配对原语逐值一致。
#[test]
fn compare_pools_reuses_paired_stats() {
    let (left_values, right_values) = mixed_ratios();
    let left_pairs: Vec<(&str, f64)> = BOXED
        .iter()
        .enumerate()
        .map(|(index, question)| (*question, left_values[index]))
        .collect();
    let right_pairs: Vec<(&str, f64)> = BOXED
        .iter()
        .enumerate()
        .map(|(index, question)| (*question, right_values[index]))
        .collect();
    let left_series = series("u10-y1/layered/1600/0", &left_pairs);
    let right_series = series("u10-y1/layered/1600/0", &right_pairs);
    let left: Pool = [(key("u10-y1", "layered", 1600), left_series)].into();
    let right: Pool = [(key("u10-y1", "layered", 1600), right_series)].into();

    let (rows, missing) = compare_pools(&left, &right, false, false);

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, CompareStatus::Compared);
    assert_eq!(rows[0].n, 12);
    assert!(missing.is_empty(), "可比条件不记缺项");
    let expected = paired(&ratios(&left_pairs), &ratios(&right_pairs));
    assert_eq!(rows[0].mean_diff, expected.mean);
    assert_eq!(rows[0].ci_low, expected.ci.map(|(low, _)| low));
    assert_eq!(rows[0].ci_high, expected.ci.map(|(_, high)| high));
    assert_eq!(rows[0].p_value, expected.p);
    assert_eq!(
        rows[0].p_adjusted, rows[0].p_value,
        "单条比较校正后等于原 p"
    );
    assert!((rows[0].left_mean.expect("应有左均值") - 0.566_666_666_666_666_6).abs() < 1e-12);
    assert!((rows[0].right_mean.expect("应有右均值") - 0.466_666_666_666_666_6).abs() < 1e-12);
}

/// 只在一侧出现的条件记 not_run，共同条件无交集题记 not_paired。
#[test]
fn compare_pools_classifies_missing_conditions() {
    let left: Pool = [
        (
            key("u1-y1", "layered", 800),
            series("u1-y1/layered/800/0", &[("q1", 0.5)]),
        ),
        (
            key("u10-y1", "layered", 1600),
            series("u10-y1/layered/1600/0", &[("q1", 0.5)]),
        ),
    ]
    .into();
    let right: Pool = [
        (
            key("u5-y1", "layered", 800),
            series("u5-y1/layered/800/0", &[("q1", 0.5)]),
        ),
        (
            key("u10-y1", "layered", 1600),
            series("u10-y1/layered/1600/0", &[("q2", 0.5)]),
        ),
    ]
    .into();

    let (rows, missing) = compare_pools(&left, &right, false, false);

    let status = |tier: &str| {
        rows.iter()
            .find(|row| row.tier == tier)
            .map(|row| row.status)
            .expect("条件应存在")
    };
    assert_eq!(status("u1-y1"), CompareStatus::NotRun);
    assert_eq!(status("u5-y1"), CompareStatus::NotRun);
    assert_eq!(status("u10-y1"), CompareStatus::NotPaired);
    assert_eq!(missing.len(), 3, "三条缺项各记一次");
    assert!(
        missing
            .iter()
            .any(|entry| entry.kind == CompareMissingKind::NotRun && entry.side == "left")
    );
    assert!(
        missing
            .iter()
            .any(|entry| entry.kind == CompareMissingKind::NotRun && entry.side == "right")
    );
    assert!(
        missing
            .iter()
            .any(|entry| entry.kind == CompareMissingKind::NotPaired && entry.side == "both")
    );
    assert!(
        rows.iter()
            .all(|row| row.n == 0 && row.p_adjusted.is_none()),
        "缺项不填零也不产出校正 p"
    );
}

/// 任一侧判分未启用时条件记 unsupported，不进入配对。
#[test]
fn compare_pools_marks_disabled_judge_unsupported() {
    let left: Pool = [(
        key("u10-y1", "layered", 1600),
        series("u10-y1/layered/1600/0", &[("q1", 0.5)]),
    )]
    .into();
    let right: Pool = [(
        key("u10-y1", "layered", 1600),
        series("u10-y1/layered/1600/0", &[("q1", 0.5)]),
    )]
    .into();

    let (rows, missing) = compare_pools(&left, &right, true, false);

    assert_eq!(rows[0].status, CompareStatus::Unsupported);
    assert_eq!(rows[0].n, 0);
    assert_eq!(rows[0].mean_diff, None);
    assert_eq!(rows[0].p_adjusted, None);
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].kind, CompareMissingKind::Unsupported);
    assert_eq!(missing[0].side, "left");
}

// =========================================================
// 产物
// =========================================================

/// 比较命令写出可解析的 JSON 与带 p_adj 列的 Markdown。
#[test]
fn run_writes_json_and_markdown() {
    let dir = temp_dir("out");
    let left_root = dir.join("left-run");
    let right_root = dir.join("right-run");
    let (left_values, right_values) = mixed_ratios();
    write_scored(&left_root, &left_values);
    write_scored(&right_root, &right_values);

    let outcome = run(
        &dir,
        CompareOptions {
            left: left_root.to_string_lossy().to_string(),
            right: right_root.to_string_lossy().to_string(),
            output: None,
            ignore_budget: false,
        },
    )
    .expect("比较应成功");

    assert_eq!(outcome.conditions, 1);
    assert_eq!(outcome.compared, 1);
    assert_eq!(outcome.dir, left_root.join(COMPARE_DIR));
    let text = std::fs::read_to_string(&outcome.json).expect("JSON 应可读");
    let artifact: CompareArtifact = serde_json::from_str(&text).expect("JSON 应可解析");
    assert_eq!(artifact.artifact_kind, COMPARE_ARTIFACT_KIND);
    assert_eq!(artifact.left.run_id, "left-run");
    assert_eq!(artifact.right.run_id, "right-run");
    assert_eq!(artifact.conditions[0].status, CompareStatus::Compared);
    assert_eq!(artifact.conditions[0].n, 12);
    assert!(artifact.conditions[0].p_adjusted.is_some());

    let markdown = std::fs::read_to_string(&outcome.markdown).expect("Markdown 应可读");
    assert!(markdown.contains("| 条件 | n |"));
    assert!(markdown.contains("p_adj"), "表头应含 p_adj 列");
    assert!(markdown.contains("u10-y1/layered/1600"));
    cleanup(&dir);
}

/// 左侧运行目录不存在时在读取产物前报错。
#[test]
fn run_rejects_unknown_run() {
    let dir = temp_dir("unknown");
    let error = run(
        &dir,
        CompareOptions {
            left: dir.join("missing").to_string_lossy().to_string(),
            right: dir.to_string_lossy().to_string(),
            output: None,
            ignore_budget: false,
        },
    )
    .expect_err("未知运行应报错");
    assert!(
        matches!(&error, RamariaError::Validation { .. }),
        "应为 Validation，实际 {error:?}"
    );
    assert!(
        error.to_string().contains("运行目录不存在"),
        "文案应提示运行目录不存在，实际 {error}"
    );
    cleanup(&dir);
}

/// 忽略预算：折叠后按档位管线保留唯一条件；同档同管线多预算报错。
#[test]
fn collapse_budget_pairs_across_budgets_and_rejects_duplicates() {
    let mut pool = Pool::new();
    pool.insert(
        key("u10-y1", "layered", 1200),
        Series {
            condition_id: "u10-y1/layered/1200/0".to_string(),
            ratios: ratios(&[("q00", 0.2)]),
        },
    );
    let collapsed = collapse_budget(&pool, "左侧").expect("单预算应可折叠");
    assert!(collapsed.contains_key(&key("u10-y1", "layered", 0)));
    assert_eq!(
        collapsed[&key("u10-y1", "layered", 0)].condition_id,
        "u10-y1/layered/1200/0",
        "原始条件标识应保留"
    );

    pool.insert(
        key("u10-y1", "layered", 1600),
        Series {
            condition_id: "u10-y1/layered/1600/0".to_string(),
            ratios: ratios(&[("q00", 0.3)]),
        },
    );
    let error = collapse_budget(&pool, "左侧").expect_err("多预算应报错");
    assert!(error.to_string().contains("同档同管线存在多个预算条件"));
}

/// 12 个固定题号（避免在断言里构造临时字符串）。
static BOXED: [&str; 12] = [
    "q00", "q01", "q02", "q03", "q04", "q05", "q06", "q07", "q08", "q09", "q10", "q11",
];
