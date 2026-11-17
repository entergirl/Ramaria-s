//! crates/ramaria-eval/src/score/grouping.rs - Ramaria 评测判分输入分组
//!
//! 设计特点:
//! - 去重与分组都以行号为序：输出顺序即输入顺序，同一产物两次判分一致
//! - 去重按「条件标识 + 题目标识」复合键取末行，重跑行覆盖旧行
//! - 分组只按条件标识切分，组内不重排，题目顺序原样保留

use std::collections::{BTreeMap, HashMap};

use crate::run::RunItemRecord;

/// 同一复合键只保留最后一行，并按末次出现顺序排列。
pub(super) fn last_occurrences(records: Vec<RunItemRecord>) -> Vec<(usize, RunItemRecord)> {
    let mut latest: HashMap<(String, String), (usize, RunItemRecord)> = HashMap::new();
    for (index, record) in records.into_iter().enumerate() {
        let key = (record.condition_id.clone(), record.question_id.clone());
        latest.insert(key, (index, record));
    }
    let mut ordered: BTreeMap<usize, RunItemRecord> = BTreeMap::new();
    for (index, record) in latest.into_values() {
        ordered.insert(index, record);
    }
    ordered.into_iter().collect()
}

/// 按条件标识分组，组内保持题目顺序。
pub(super) fn group_by_condition(
    entries: Vec<(usize, RunItemRecord)>,
) -> BTreeMap<String, Vec<(usize, RunItemRecord)>> {
    let mut grouped: BTreeMap<String, Vec<(usize, RunItemRecord)>> = BTreeMap::new();
    for (index, record) in entries {
        grouped
            .entry(record.condition_id.clone())
            .or_default()
            .push((index, record));
    }
    grouped
}
