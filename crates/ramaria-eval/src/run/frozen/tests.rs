//! crates/ramaria-eval/src/run/frozen/tests.rs - Ramaria 可答题集冻结单元测试
//!
//! 设计特点:
//! - 用最小运行产物夹具（run.json + items.jsonl）覆盖冻结与核对两条路径
//! - 覆盖 gold 判定冲突、语料身份不一致与运行产物缺失三类错误
//! - 不装配引擎、不读语料、不写 `.eval` 目录

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::*;
use crate::run::workspace::{ITEMS_FILE, RUN_FILE};

// =========================================================
// 夹具
// =========================================================

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let dir = std::env::temp_dir().join(format!("ramaria-eval-freeze-{tag}-{nanos}"));
    std::fs::create_dir_all(&dir).expect("临时目录应可创建");
    dir
}

const CORPUS_SHA: &str = "67eb8678fe36953de18c0aa97908259599023827de543c17a4b20c42b08ca4ee";

fn item(question_id: &str, tier: &str, gold: &[&str], corpus_sha: &str) -> String {
    serde_json::json!({
        "question_id": question_id,
        "tier": tier,
        "gold_message_ids": gold,
        "conditions": {
            "corpus_name": "lifebench",
            "corpus_version": "2.0",
            "corpus_sha256": corpus_sha,
        }
    })
    .to_string()
}

fn write_run(root: &Path, run_id: &str, sample: usize, items: &[String]) {
    std::fs::create_dir_all(root).expect("运行根应可创建");
    let state = serde_json::json!({
        "artifact_kind": "ramaria_eval_run",
        "schema_version": 2,
        "run_id": run_id,
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z",
        "status": "completed",
        "matrix": {
            "run": {
                "corpus": "lifebench",
                "language": "zh",
                "tiers": ["u1-y1"],
                "pipelines": ["layered"],
                "budgets": [800],
                "question_sample": sample
            },
            "answer_models": []
        },
        "language": "zh",
        "tiers": [],
        "conditions": [],
        "elapsed_ms": 0,
        "warnings": []
    });
    std::fs::write(
        root.join(RUN_FILE),
        serde_json::to_string_pretty(&state).expect("状态应可序列化"),
    )
    .expect("状态应可写");
    let body = items.join("\n") + "\n";
    std::fs::write(root.join(ITEMS_FILE), body).expect("逐题产物应可写");
}

fn options(runs: &[PathBuf], output: PathBuf, check: bool) -> FreezeOptions {
    FreezeOptions {
        runs: runs
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
        output: Some(output),
        check,
    }
}

// =========================================================
// 冻结
// =========================================================

/// 两档题集按 gold 是否为空切分，题号字典序、哈希可复算、文件可核对。
#[test]
fn freeze_derives_answerable_set_and_hashes() {
    let dir = temp_dir("ok");
    let main = dir.join("v32-main");
    write_run(
        &main,
        "v32-main",
        300,
        &[
            item("q3", "u1-y1", &["m1"], CORPUS_SHA),
            item("q1", "u1-y1", &["m2"], CORPUS_SHA),
            item("q2", "u1-y1", &[], CORPUS_SHA),
            item("q9", "u10-y1", &["m3"], CORPUS_SHA),
            item("q8", "u10-y1", &[], CORPUS_SHA),
        ],
    );
    let m2 = dir.join("v32-m2");
    write_run(
        &m2,
        "v32-m2",
        300,
        &[
            item("q9", "u10-y1", &["m3"], CORPUS_SHA),
            item("q8", "u10-y1", &[], CORPUS_SHA),
        ],
    );
    let output = dir.join("frozen");
    let report = freeze(
        &dir,
        &options(&[main.clone(), m2.clone()], output.clone(), false),
    )
    .expect("冻结应成功");
    assert_eq!(report.files.len(), 2);

    let u1 = report
        .files
        .iter()
        .find(|file| file.tier == "u1-y1")
        .expect("应有 u1 档");
    assert_eq!(u1.total, 3);
    assert_eq!(u1.answerable, 2);
    assert_eq!(u1.corpus_sha256, CORPUS_SHA);
    assert_eq!(
        u1.question_set_sha256,
        hash_question_set(&["q1".to_string(), "q3".to_string()])
    );

    let u10 = report
        .files
        .iter()
        .find(|file| file.tier == "u10-y1")
        .expect("应有 u10 档");
    assert_eq!(u10.total, 2);
    assert_eq!(u10.answerable, 1);

    let frozen_text = std::fs::read_to_string(&u1.path).expect("冻结文件应可读");
    let frozen: FrozenQuestions = serde_json::from_str(&frozen_text).expect("冻结文件应可解析");
    assert_eq!(
        frozen.question_ids,
        vec!["q1".to_string(), "q3".to_string()]
    );
    assert_eq!(frozen.question_sample, Some(300));

    // 同一命令再跑一次 --check 通过；改写文件后核对失败。
    freeze(&dir, &options(&[main.clone(), m2], output.clone(), true)).expect("核对应通过");
    std::fs::write(&u1.path, "{}\n").expect("冻结文件应可改写");
    let error = freeze(&dir, &options(&[main], output, true)).expect_err("改写后核对应失败");
    assert!(
        matches!(&error, RamariaError::Validation { .. }),
        "应为 Validation，实际 {error:?}"
    );

    std::fs::remove_dir_all(&dir).ok();
}

/// 同一题在不同管线 / 运行的 gold 判定冲突时拒绝冻结。
#[test]
fn freeze_rejects_inconsistent_gold() {
    let dir = temp_dir("conflict");
    let main = dir.join("main");
    write_run(
        &main,
        "main",
        300,
        &[
            item("q1", "u1-y1", &["m1"], CORPUS_SHA),
            item("q1", "u1-y1", &[], CORPUS_SHA),
        ],
    );
    let error =
        freeze(&dir, &options(&[main], dir.join("frozen"), false)).expect_err("gold 冲突应被拒绝");
    assert!(error.to_string().contains("可答性"), "实际 {error}");
    std::fs::remove_dir_all(&dir).ok();
}

/// 跨运行语料身份不一致时拒绝冻结。
#[test]
fn freeze_rejects_inconsistent_corpus() {
    let dir = temp_dir("corpus");
    let first = dir.join("first");
    let second = dir.join("second");
    write_run(
        &first,
        "first",
        300,
        &[item("q1", "u1-y1", &["m1"], CORPUS_SHA)],
    );
    write_run(
        &second,
        "second",
        300,
        &[item("q1", "u1-y1", &["m1"], "ffff")],
    );
    let error = freeze(&dir, &options(&[first, second], dir.join("frozen"), false))
        .expect_err("语料身份冲突应被拒绝");
    assert!(error.to_string().contains("语料身份"), "实际 {error}");
    std::fs::remove_dir_all(&dir).ok();
}

/// 运行产物缺失时返回结构化错误，文案带路径。
#[test]
fn freeze_rejects_missing_run() {
    let dir = temp_dir("missing");
    let missing = dir.join("nope");
    let error = freeze(&dir, &options(&[missing], dir.join("frozen"), false))
        .expect_err("缺失运行应被拒绝");
    assert!(
        matches!(&error, RamariaError::Io { .. }),
        "应为 Io，实际 {error:?}"
    );
    assert!(error.to_string().contains("运行状态"), "实际 {error}");
    std::fs::remove_dir_all(&dir).ok();
}
