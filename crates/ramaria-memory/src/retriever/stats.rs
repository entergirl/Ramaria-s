//! crates/ramaria-memory/src/retriever/stats.rs - Ramaria 检索候选规模统计
//!
//! 设计特点:
//! - 只读内存：遍历已加载的文档视图求平均字符数，不加锁、不做 I/O
//! - 口径与配额估算对齐：L2 计入标题与摘要间的分隔开销，utt 按块原文计
//! - utt 块体积大，只取固定数量的样本求均值，避免每次召回全量扫描
//! - 空通道返回 `None`，由调用方按历史值回退
//! - 纯函数式计算，结果只依赖当前索引内容

use super::Retriever;
use super::types::CandidateStats;

/// utt 块均长的抽样上限（块原文体积大，不做全量统计）。
const UTT_SAMPLE_LIMIT: usize = 64;

/// L2 单元在配额口径下的固定开销（标题与摘要间的分隔字符）。
const L2_UNIT_SEPARATOR_CHARS: usize = 3;

impl Retriever {
    /// 统计当前索引中各通道候选单元的平均字符数。
    ///
    /// 口径:
    /// - L1：全部摘要 `summary` 的平均字符数；
    /// - L2：`title + summary + 3`（分隔开销）的平均字符数；
    /// - utt：按块 id 升序取至多 64 条的 `block_text` 平均字符数
    ///   （固定取样保证同一索引内容得到同一结果）。
    ///
    /// 返回:
    /// - 各通道均长；通道无文档时为 `None`。
    ///
    /// 说明:
    /// - 均长为 `0.0` 的极端文档（空摘要）由调用方按"无有效统计"处理。
    pub fn candidate_stats(&self) -> CandidateStats {
        CandidateStats {
            l1_avg_chars: average_chars(
                self.l1_docs.values().map(|doc| doc.summary.chars().count()),
            ),
            l2_avg_chars: average_chars(self.l2_docs.values().map(|doc| {
                doc.title.chars().count() + doc.summary.chars().count() + L2_UNIT_SEPARATOR_CHARS
            })),
            utt_avg_chars: self.utt_sample_average(),
        }
    }

    /// utt 块均长：按块 id 升序取至多 `UTT_SAMPLE_LIMIT` 条求平均。
    fn utt_sample_average(&self) -> Option<f64> {
        let mut ids: Vec<i64> = self.utt_docs.keys().copied().collect();
        ids.sort_unstable();
        ids.truncate(UTT_SAMPLE_LIMIT);
        let chars = ids
            .iter()
            .filter_map(|id| self.utt_docs.get(id))
            .map(|doc| doc.block_text.chars().count());
        average_chars(chars)
    }
}

/// 求一组字符数的平均值（空集返回 `None`）。
fn average_chars(values: impl Iterator<Item = usize>) -> Option<f64> {
    let mut sum = 0usize;
    let mut count = 0usize;
    for value in values {
        sum += value;
        count += 1;
    }
    (count > 0).then(|| sum as f64 / count as f64)
}

// =========================================================
// 单元测试
// =========================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retriever::types::{L1DocView, L2DocView, UttDocView};
    use uuid::Uuid;

    fn l1(summary: &str) -> L1DocView {
        L1DocView {
            id: Uuid::new_v4(),
            summary: summary.to_string(),
            keywords: None,
            persona_uid: Some("char-0001".to_string()),
            created_at: 1_000,
            occurred_at: 1_000,
            salience: 0.5,
            last_accessed_at: None,
        }
    }

    fn l2(id: i64, title: &str, summary: &str) -> L2DocView {
        L2DocView {
            id,
            title: title.to_string(),
            summary: summary.to_string(),
            keywords: None,
            attitude: None,
            paraphrase: None,
            persona_uid: "char-0001".to_string(),
            share: 0.8,
            confidence: 0.9,
            created_at: 1_000,
            start: 1_000,
            end: 2_000,
            salience: 0.5,
        }
    }

    fn utt(id: i64, text: &str) -> UttDocView {
        UttDocView {
            id,
            persona_uid: "char-0001".to_string(),
            session_id: Uuid::new_v4(),
            block_text: text.to_string(),
            msg_count: 2,
            created_at: 1_000,
        }
    }

    /// 空索引：三个通道均无统计。
    #[test]
    fn empty_index_reports_no_stats() {
        let stats = Retriever::new().candidate_stats();
        assert_eq!(stats, CandidateStats::default());
        assert_eq!(stats.l1_avg_chars, None);
        assert_eq!(stats.l2_avg_chars, None);
        assert_eq!(stats.utt_avg_chars, None);
    }

    /// 已知长度文档：L1 取摘要，L2 计入分隔开销，utt 取块原文。
    #[test]
    fn averages_follow_unit_char_counts() {
        let mut retriever = Retriever::new();
        retriever.index_l1(&l1("四个汉字"));
        retriever.index_l1(&l1("八个汉字八个汉字"));
        retriever.index_l2(&l2(1, "标题四字", "摘要四个汉字"));
        retriever.index_utt(&utt(1, "十个汉字十个汉字十个"), None);

        let stats = retriever.candidate_stats();
        // (4 + 8) / 2
        assert_eq!(stats.l1_avg_chars, Some(6.0));
        // 4 + 6 + 3 = 13
        assert_eq!(stats.l2_avg_chars, Some(13.0));
        // 10 个字符（"十个汉字十个汉字十个" = 10 字）
        assert_eq!(stats.utt_avg_chars, Some(10.0));
    }

    /// utt 只取至多 64 条样本，且取样固定（按块 id 升序）。
    #[test]
    fn utt_samples_at_most_limit_deterministically() {
        let mut retriever = Retriever::new();
        retriever.index_utt(&utt(1, "短"), None);
        for id in 2..=(UTT_SAMPLE_LIMIT as i64 + 1) {
            retriever.index_utt(&utt(id, "长块原文"), None);
        }
        let stats = retriever.candidate_stats();
        // 取样按 id 升序取前 64 条：id=1 的 1 字块 + 63 条 4 字块
        assert_eq!(stats.utt_avg_chars, Some((1.0 + 4.0 * 63.0) / 64.0));
    }
}
