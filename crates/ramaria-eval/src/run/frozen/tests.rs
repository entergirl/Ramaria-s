//! crates/ramaria-eval/src/run/frozen/tests.rs - Ramaria 可答题集冻结单元测试
//!
//! 设计特点:
//! - 用最小运行产物夹具（run.json + items.jsonl）覆盖冻结与核对两条路径
//! - 覆盖 gold 判定冲突、语料身份不一致与运行产物缺失三类错误
//! - 不装配引擎、不读语料、不写 `.eval` 目录

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::*;
use crate::baseline::{ARTIFACT_KIND, ARTIFACT_SCHEMA_VERSION, MANIFEST_FILE, QRELS_FILE};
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

// =========================================================
// 运行接入（apply）
// =========================================================

/// 写一个可加载的空白档位目录，返回已校验档位。
fn tier_fixture(root: &Path, tier_id: &str, question_ids: &[&str]) -> BaselineTier {
    let dir = root.join(tier_id);
    std::fs::create_dir_all(&dir).expect("档位目录应可创建");
    let manifest = serde_json::json!({
        "artifact_kind": ARTIFACT_KIND,
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "baseline_id": format!("lifebench-2.0-zh-{tier_id}"),
        "created_at": "2026-01-01T00:00:00Z",
        "corpus": {
            "name": "lifebench",
            "version": "2.0",
            "language": "zh",
            "file_name": "lifebench.json",
            "sha256": CORPUS_SHA,
            "size": 1,
            "qa_total": question_ids.len(),
            "sample_ids": ["s1"]
        },
        "tier": {
            "id": tier_id,
            "users": 1,
            "memory_start": "2025-12-01",
            "memory_end": "2025-12-31",
            "query_end": "2026-01-15",
            "span_days": 31,
            "sample_ids": ["s1"]
        },
        "qa": { "total": question_ids.len(), "in_window": question_ids.len() },
        "pipeline": {
            "crate_version": "0.0.0",
            "schema_version": 5,
            "prompt_template_version": "v1",
            "pipeline_version": "test",
            "code_fingerprint": "fingerprint"
        },
        "memory_model": { "kind": "local", "model": "m", "temperature": 0.0, "max_tokens": 16 },
        "embedding": { "fingerprint": "e", "dimension": 8 },
        "index": { "status": "ready", "loaded": 1, "total": 1 },
        "counts": {
            "personas": 1, "sessions": 1, "messages": 2,
            "l1": 1, "l2": 0, "l3": 0, "unabsorbed_l1": 0
        },
        "timing": { "build_elapsed_ms": 1 },
        "warnings": []
    });
    std::fs::write(
        dir.join(MANIFEST_FILE),
        serde_json::to_string_pretty(&manifest).expect("清单应可序列化"),
    )
    .expect("清单应可写");

    let mut body = String::new();
    for question_id in question_ids {
        let row = serde_json::json!({
            "question_id": question_id,
            "sample_key": "s1",
            "ask_time": "2025-12-02",
            "ask_time_ms": 1_765_000_000_000i64,
            "question": "问题",
            "answer": "答案",
            "category": [0],
            "question_type": ["Single_hop"],
            "evidence": ["chat1"],
            "gold_message_ids": ["m1"],
            "score_points": [{ "description": "要点", "score": 10.0 }]
        });
        body.push_str(&serde_json::to_string(&row).expect("qrels 应可序列化"));
        body.push('\n');
    }
    std::fs::write(dir.join(QRELS_FILE), body).expect("qrels 应可写");

    BaselineTier::load(&dir).expect("档位夹具应可加载")
}

/// 构造冻结文件（题号须由调用方按字典序传入）。
fn frozen_fixture(tier: &str, question_ids: &[&str]) -> FrozenQuestions {
    let ids: Vec<String> = question_ids.iter().map(|id| id.to_string()).collect();
    FrozenQuestions {
        artifact_kind: FROZEN_ARTIFACT_KIND.to_string(),
        schema_version: FROZEN_SCHEMA_VERSION,
        corpus: "lifebench".to_string(),
        corpus_version: "2.0".to_string(),
        corpus_sha256: CORPUS_SHA.to_string(),
        tier: tier.to_string(),
        question_sample: Some(300),
        total: 300,
        answerable: ids.len(),
        question_set_sha256: hash_question_set(&ids),
        question_ids: ids,
    }
}

/// 写出冻结文件到指定目录。
fn write_frozen(dir: &Path, frozen: &FrozenQuestions) {
    std::fs::create_dir_all(dir).expect("冻结目录应可创建");
    let path = dir.join(format!("answerable-{}.json", tier_slug(&frozen.tier)));
    std::fs::write(
        path,
        serde_json::to_string_pretty(frozen).expect("冻结文件应可序列化"),
    )
    .expect("冻结文件应可写");
}

/// 构造只声明冻结目录的矩阵。
fn matrix_with(frozen_dir: &Path, overrides: serde_json::Value) -> RunMatrix {
    serde_json::from_value(serde_json::json!({
        "run": {
            "corpus": "lifebench",
            "language": "zh",
            "tiers": ["u1-y1"],
            "pipelines": ["layered"],
            "budgets": [1600],
            "frozen_dir": frozen_dir.to_string_lossy(),
            "config_overrides": overrides,
            "retry_limit": 2
        },
        "answer_models": [{
            "kind": "cloud",
            "base_url": "https://example.invalid/v1",
            "model": "m"
        }]
    }))
    .expect("矩阵夹具应可构造")
}

/// 按冻结题号过滤并重排：顺序取冻结文件，状态记录哈希与可答数。
#[test]
fn apply_filters_and_orders_rows() {
    let dir = temp_dir("apply-ok");
    let frozen_dir = dir.join("frozen");
    let tier = tier_fixture(&dir, "u1-y1", &["q3", "q1", "q2"]);
    write_frozen(&frozen_dir, &frozen_fixture("u1-y1", &["q1", "q3"]));

    let mut tiers = vec![tier];
    let applied = apply(
        &matrix_with(&frozen_dir, serde_json::json!({})),
        &dir,
        &mut tiers,
    )
    .expect("冻结过滤应成功")
    .expect("应返回冻结记录");

    let ids: Vec<&str> = tiers[0]
        .rows
        .iter()
        .map(|row| row.question_id.as_str())
        .collect();
    assert_eq!(ids, vec!["q1", "q3"], "行顺序应取冻结文件的题号顺序");
    assert_eq!(applied.state.dir, frozen_dir.to_string_lossy());
    assert_eq!(applied.state.tiers.len(), 1);
    assert_eq!(applied.state.tiers[0].tier, "u1-y1");
    assert_eq!(applied.state.tiers[0].answerable, 2);
    assert_eq!(applied.state.tiers[0].total, 300);
    assert_eq!(
        applied.state.tiers[0].question_set_sha256,
        hash_question_set(&["q1".to_string(), "q3".to_string()])
    );
    assert!(applied.lines[0].contains("冻结 2/300"), "提示行应带可答数");
    std::fs::remove_dir_all(&dir).ok();
}

/// 未声明冻结目录时不做过滤，返回 None。
#[test]
fn apply_is_noop_without_frozen_dir() {
    let dir = temp_dir("apply-none");
    let tier = tier_fixture(&dir, "u1-y1", &["q2", "q1"]);
    let mut tiers = vec![tier];
    let matrix: RunMatrix = serde_json::from_value(serde_json::json!({
        "run": {
            "corpus": "lifebench",
            "language": "zh",
            "tiers": ["u1-y1"],
            "pipelines": ["layered"],
            "budgets": [1600]
        },
        "answer_models": [{
            "kind": "cloud",
            "base_url": "https://example.invalid/v1",
            "model": "m"
        }]
    }))
    .expect("矩阵夹具应可构造");

    assert!(
        apply(&matrix, &dir, &mut tiers)
            .expect("缺省不应报错")
            .is_none()
    );
    assert_eq!(tiers[0].rows.len(), 2, "未启用冻结时题目保持原样");
    std::fs::remove_dir_all(&dir).ok();
}

/// 题集哈希与文件记录不一致被拒绝。
#[test]
fn apply_rejects_hash_mismatch() {
    let dir = temp_dir("apply-hash");
    let frozen_dir = dir.join("frozen");
    let tier = tier_fixture(&dir, "u1-y1", &["q1", "q2"]);
    let mut frozen = frozen_fixture("u1-y1", &["q1"]);
    frozen.question_set_sha256 = "deadbeef".to_string();
    write_frozen(&frozen_dir, &frozen);

    let mut tiers = vec![tier];
    let error = apply(
        &matrix_with(&frozen_dir, serde_json::json!({})),
        &dir,
        &mut tiers,
    )
    .expect_err("哈希不一致应报错");
    assert!(error.to_string().contains("哈希不一致"), "实际 {error}");
    std::fs::remove_dir_all(&dir).ok();
}

/// 冻结题号不存在于档位时被拒绝，文案带题号。
#[test]
fn apply_rejects_missing_question() {
    let dir = temp_dir("apply-missing");
    let frozen_dir = dir.join("frozen");
    let tier = tier_fixture(&dir, "u1-y1", &["q1", "q2"]);
    write_frozen(&frozen_dir, &frozen_fixture("u1-y1", &["q1", "q9"]));

    let mut tiers = vec![tier];
    let error = apply(
        &matrix_with(&frozen_dir, serde_json::json!({})),
        &dir,
        &mut tiers,
    )
    .expect_err("题号缺失应报错");
    assert!(error.to_string().contains("q9"), "实际 {error}");
    assert!(error.to_string().contains("不存在"), "实际 {error}");
    std::fs::remove_dir_all(&dir).ok();
}

/// 冻结题号重复或未排序时被拒绝。
#[test]
fn apply_rejects_duplicate_question() {
    let dir = temp_dir("apply-dup");
    let frozen_dir = dir.join("frozen");
    let tier = tier_fixture(&dir, "u1-y1", &["q1", "q2"]);
    let mut frozen = frozen_fixture("u1-y1", &["q1", "q2"]);
    frozen.question_ids = vec!["q1".to_string(), "q1".to_string()];
    frozen.answerable = 2;
    frozen.question_set_sha256 = hash_question_set(&frozen.question_ids);
    write_frozen(&frozen_dir, &frozen);

    let mut tiers = vec![tier];
    let error = apply(
        &matrix_with(&frozen_dir, serde_json::json!({})),
        &dir,
        &mut tiers,
    )
    .expect_err("题号重复应报错");
    assert!(
        error.to_string().contains("重复或未按字典序"),
        "实际 {error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// 冻结文件的档位与档位标识不一致时被拒绝。
#[test]
fn apply_rejects_cross_tier() {
    let dir = temp_dir("apply-tier");
    let frozen_dir = dir.join("frozen");
    let tier = tier_fixture(&dir, "u1-y1", &["q1", "q2"]);
    let mut frozen = frozen_fixture("u1-y1", &["q1"]);
    frozen.tier = "u10-y1".to_string();
    std::fs::create_dir_all(&frozen_dir).expect("冻结目录应可创建");
    std::fs::write(
        frozen_dir.join("answerable-u1-y1.json"),
        serde_json::to_string_pretty(&frozen).expect("冻结文件应可序列化"),
    )
    .expect("冻结文件应可写");

    let mut tiers = vec![tier];
    let error = apply(
        &matrix_with(&frozen_dir, serde_json::json!({})),
        &dir,
        &mut tiers,
    )
    .expect_err("跨档冻结文件应报错");
    assert!(error.to_string().contains("档位不匹配"), "实际 {error}");
    std::fs::remove_dir_all(&dir).ok();
}

/// 基线臂与 M2R 臂引用同一冻结目录时题号顺序逐项一致。
#[test]
fn baseline_and_m2r_share_question_order() {
    let dir = temp_dir("apply-arms");
    let frozen_dir = dir.join("frozen");
    write_frozen(&frozen_dir, &frozen_fixture("u1-y1", &["q1", "q3", "q5"]));

    let baseline = matrix_with(
        &frozen_dir,
        serde_json::json!({
            "injection_budget.enabled": false,
            "retrieval.memory_layer_budget_chars": 1600,
            "utt.excerpt_max_chars": 0,
            "retrieval.l1_retrieve_top_k": 20,
            "retrieval.l2_retrieve_top_k": 20,
            "utt.retrieve_top_k": 20,
            "retrieval.rag_max_memories": 20,
            "decay.enabled": true
        }),
    );
    let m2r = matrix_with(&frozen_dir, serde_json::json!({}));

    let mut baseline_tiers = vec![tier_fixture(&dir, "u1-y1", &["q5", "q2", "q1", "q3"])];
    let mut m2r_tiers = vec![tier_fixture(&dir, "u1-y1", &["q5", "q2", "q1", "q3"])];
    let baseline_applied = apply(&baseline, &dir, &mut baseline_tiers)
        .expect("基线臂应成功")
        .expect("基线臂应返回冻结记录");
    let m2r_applied = apply(&m2r, &dir, &mut m2r_tiers)
        .expect("M2R 臂应成功")
        .expect("M2R 臂应返回冻结记录");

    let baseline_ids: Vec<&str> = baseline_tiers[0]
        .rows
        .iter()
        .map(|row| row.question_id.as_str())
        .collect();
    let m2r_ids: Vec<&str> = m2r_tiers[0]
        .rows
        .iter()
        .map(|row| row.question_id.as_str())
        .collect();
    assert_eq!(baseline_ids, vec!["q1", "q3", "q5"]);
    assert_eq!(baseline_ids, m2r_ids, "两臂题号顺序必须一致");
    assert_eq!(baseline_applied.state, m2r_applied.state);
    std::fs::remove_dir_all(&dir).ok();
}
