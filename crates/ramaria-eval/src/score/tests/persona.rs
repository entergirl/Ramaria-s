//! crates/ramaria-eval/src/score/tests/persona.rs - Ramaria 评测人格三维入口测试
//!
//! 设计特点:
//! - 走 `finish` 全链路：工作库里只有一行风格规则，语气维必须拿到基线才出分
//! - 三维按题计一次：多标签题不重复计入，无回复题不参与，语气解析失败只计数
//! - 逐题产物与条件汇总两处同时断言，避免只锁聚合而漏掉逐题口径字段

use std::sync::Arc;

use ramaria_testkit::MockLlm;

use super::fixtures::write_style_stats;
use super::{failure_record, judge_for, observation, record, temp_dir, write_run};
use crate::run::WORK_DIR;
use crate::score::{SCORE_DIR, SCORED_FILE, ScoredItem, finish, read_state};

/// 人格三维按题计一次：多标签题不重复计入，语气维失败只计数，无回复题不参与。
#[tokio::test]
async fn persona_columns_score_once_per_question() {
    let dir = temp_dir("persona");
    // 语气参考取人格基线：工作库里放一行风格规则，基线才有来源。
    write_style_stats(
        &dir.join(WORK_DIR).join("u1-m1").join("ramaria.db"),
        "回复很短，语气随意",
    )
    .await;
    let mut good = record(
        "q1",
        &["m1"],
        Some("别难过，我理解你，会好的"),
        Some(observation(&[], &[], &[])),
    );
    good.question = "今天被领导批评了，好难过".to_string();
    good.category = vec![0, 2];
    good.score_points.clear();

    let mut failed_tone = record(
        "q2",
        &["m1"],
        Some("我知道了"),
        Some(observation(&[], &[], &[])),
    );
    failed_tone.question = "我升职了，太开心了".to_string();
    failed_tone.score_points.clear();

    write_run(&dir, &[good, failed_tone, failure_record("q3", &["m1"])]);

    let mock = Arc::new(MockLlm::new(""));
    mock.set_responses(vec![
        "4".to_string(),
        "看不出语气".to_string(),
        "看不出语气".to_string(),
    ]);
    let state = read_state(&dir).expect("运行状态应可读");
    let (report, _usage) = finish(&dir, state, Vec::new(), Some(judge_for(&mock, &dir)))
        .await
        .expect("判分应成功");

    let condition = &report.conditions[0];
    let persona = condition.persona.as_ref().expect("应有三维汇总");
    assert_eq!(persona.questions, 2, "无回复的失败题不参与");
    assert_eq!(persona.tone, Some(4.0), "只算解析成功的一题");
    assert_eq!(persona.tone_failed, 1);
    assert_eq!(persona.emotion, Some(0.5), "1.0 与 0.0 的均值");
    assert_eq!(persona.fact, Some(0.0), "参考仅两字且回复无重叠");
    assert_eq!(persona.fact_variant, "keyword", "无嵌入时用纯关键词");
    assert_eq!(persona.tone_reference, "persona_baseline");
    assert_eq!(mock.chat_calls(), 3, "两题语气单票 + 一次重试");

    let items: Vec<ScoredItem> = std::fs::read_to_string(dir.join(SCORE_DIR).join(SCORED_FILE))
        .expect("逐题产物应可读")
        .lines()
        .map(|line| serde_json::from_str(line).expect("逐题行应可解析"))
        .collect();
    let first = items[0].persona.as_ref().expect("q1 应有三维结果");
    assert_eq!(first.tone, Some(4));
    assert_eq!(first.reference, "gold_answer", "事实维口径未变");
    assert_eq!(
        first.tone_reference, "persona_baseline",
        "语气维参考取人格基线"
    );
    assert_eq!(items[1].persona.as_ref().and_then(|item| item.tone), None);
    assert!(items[2].persona.is_none(), "失败题不参与三维");

    let _ = std::fs::remove_dir_all(&dir);
}
