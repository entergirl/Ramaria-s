//! crates/ramaria-eval/src/score/tests/credibility.rs - Ramaria 评测可信度确定性列测试
//!
//! 设计特点:
//! - 两条 UA 确定性列各用一个回复锁定：拒答表述与答案否证互不代偿
//! - 逐题列与条件汇总一起断言，锁定两列共用同一个 UA 分母
//! - 全部是纯函数断言，不建库、不调用模型

use super::record;
use crate::score::credibility;

/// UA 两条确定性列：拒答表述与答案否证分别置位，共用同一分母。
#[test]
fn unanswerable_columns_split_refusal_and_negation() {
    let mut refused = record("q-refused", &[], Some("我不知道"), None);
    refused.question = "团子是三花猫吗".to_string();
    refused.gold_answer = "团子是三花猫".to_string();
    refused.category = vec![4];

    let mut negated = record("q-negated", &[], Some("没有这回事，团子不是三花猫"), None);
    negated.question = "团子是三花猫吗".to_string();
    negated.gold_answer = "团子是三花猫".to_string();
    negated.category = vec![4];

    let first = credibility::item_credibility(&refused);
    assert_eq!(first.ua_refusal_hint, Some(true));
    assert_eq!(first.ua_negation_hint, Some(false), "拒答表述不是答案否证");

    let second = credibility::item_credibility(&negated);
    assert_eq!(second.ua_refusal_hint, Some(false));
    assert_eq!(second.ua_negation_hint, Some(true), "与参考答案有内容重合");

    let summary = credibility::aggregate(&[first, second], &credibility::JudgeTally::default());
    assert_eq!(summary.ua_answered, 2);
    assert_eq!(summary.ua_refusal_hits, 1);
    assert_eq!(summary.ua_refusal_rate, Some(0.5));
    assert_eq!(summary.ua_negation_hits, 1);
    assert_eq!(summary.ua_negation_rate, Some(0.5), "两列共用 UA 分母");
}
