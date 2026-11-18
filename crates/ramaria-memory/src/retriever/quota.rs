//! crates/ramaria-memory/src/retriever/quota.rs - Ramaria 检索条数配额解析
//!
//! 设计特点:
//! - 纯函数：按预算与候选单元均长换算条数配额，零 I/O、无状态
//! - 显式优先：配置键非 0 时原样保留，只有 0 才按预算自动估算
//! - 估算区间固定 4–20，避免极小预算召回为空、极大预算无限放大候选
//! - 无统计时回退历史值（L1 4 / L2 2 / UTT 3），行为可解释
//! - 配额只决定召回条数，不改变渲染预算与分数口径

use ramaria_core::config::{RetrievalConfig, UttConfig};

use super::types::CandidateStats;

/// 自动估算的最小条数。
const MIN_TOP_K: usize = 4;
/// 自动估算的最大条数。
const MAX_TOP_K: usize = 20;
/// 无统计时的 L1 条数回退值。
const FALLBACK_L1_TOP_K: u32 = 4;
/// 无统计时的 L2 条数回退值。
const FALLBACK_L2_TOP_K: u32 = 2;
/// 无统计时的 utt 条数回退值。
const FALLBACK_UTT_TOP_K: u32 = 3;

/// 按预算与单元均长解析本次召回的条数配额。
///
/// 规则:
/// - `l1_retrieve_top_k` / `l2_retrieve_top_k` / `rag_max_memories` /
///   `utt.retrieve_top_k` 的显式非 0 值优先，原样保留；
/// - L1 / L2 的 0 值按 `memory_budget_chars`（脉络层有效预算）估算；
/// - utt 的 0 值按 `utt.max_block_chars`（原文片段预算）估算；
/// - `rag_max_memories` 的 0 值取解析后的 `l1 + l2` 并钳制到 4–20；
/// - 估算 = `ceil(预算 / 均长)` 后钳制 4–20；无统计（`None` / 非正值）回退历史值。
///
/// 参数:
/// - `retrieval`: 摘要路检索配置（`[retrieval]`）。
/// - `utt`: 原文通道配置（`[utt]`）。
/// - `stats`: 当前索引的候选单元均长。
/// - `memory_budget_chars`: 脉络层有效字符预算（评测 `max_chars` 或配置键）。
///
/// 返回:
/// - 解析后的两份配置克隆（入参不被修改）。
pub fn resolve_recall_quotas(
    retrieval: &RetrievalConfig,
    utt: &UttConfig,
    stats: &CandidateStats,
    memory_budget_chars: usize,
) -> (RetrievalConfig, UttConfig) {
    let mut retrieval = retrieval.clone();
    let mut utt = utt.clone();

    if retrieval.l1_retrieve_top_k == 0 {
        retrieval.l1_retrieve_top_k =
            auto_top_k(memory_budget_chars, stats.l1_avg_chars, FALLBACK_L1_TOP_K);
    }
    if retrieval.l2_retrieve_top_k == 0 {
        retrieval.l2_retrieve_top_k =
            auto_top_k(memory_budget_chars, stats.l2_avg_chars, FALLBACK_L2_TOP_K);
    }
    if retrieval.rag_max_memories == 0 {
        let total = retrieval.l1_retrieve_top_k as usize + retrieval.l2_retrieve_top_k as usize;
        retrieval.rag_max_memories = total.clamp(MIN_TOP_K, MAX_TOP_K) as u32;
    }
    if utt.retrieve_top_k == 0 {
        utt.retrieve_top_k = auto_top_k(
            utt.max_block_chars as usize,
            stats.utt_avg_chars,
            FALLBACK_UTT_TOP_K,
        );
    }

    (retrieval, utt)
}

/// 估算单通道条数：`ceil(预算 / 均长)` 钳制到 4–20。
///
/// 说明:
/// - 均长缺失或非正值（空摘要等）时回退历史值，不做除法；
/// - 预算为 0 时按最小条数处理（由上层预算裁剪决定最终注入量）。
fn auto_top_k(budget: usize, avg_chars: Option<f64>, fallback: u32) -> u32 {
    match avg_chars {
        Some(avg) if avg > 0.0 => {
            let estimate = (budget as f64 / avg).ceil();
            let estimate = estimate.max(0.0) as usize;
            estimate.clamp(MIN_TOP_K, MAX_TOP_K) as u32
        }
        _ => fallback,
    }
}

// =========================================================
// 单元测试
// =========================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(l1: Option<f64>, l2: Option<f64>, utt: Option<f64>) -> CandidateStats {
        CandidateStats {
            l1_avg_chars: l1,
            l2_avg_chars: l2,
            utt_avg_chars: utt,
        }
    }

    /// 键值为 0：按预算与均长估算（ceil 后落在区间内）。
    #[test]
    fn zero_keys_estimate_from_budget_and_average() {
        let retrieval = RetrievalConfig::default();
        let utt = UttConfig::default();
        let (resolved, resolved_utt) = resolve_recall_quotas(
            &retrieval,
            &utt,
            &stats(Some(100.0), Some(200.0), Some(500.0)),
            1600,
        );
        // 1600 / 100 = 16，1600 / 200 = 8；rag 取 16 + 8 钳制到 20
        assert_eq!(resolved.l1_retrieve_top_k, 16);
        assert_eq!(resolved.l2_retrieve_top_k, 8);
        assert_eq!(resolved.rag_max_memories, 20);
        // 1500 / 500 = 3 → 钳制到下限 4
        assert_eq!(resolved_utt.retrieve_top_k, 4);
    }

    /// 显式非 0 值优先，估算不覆盖。
    #[test]
    fn explicit_values_take_priority() {
        let retrieval = RetrievalConfig {
            l1_retrieve_top_k: 7,
            l2_retrieve_top_k: 3,
            rag_max_memories: 9,
            ..Default::default()
        };
        let utt = UttConfig {
            retrieve_top_k: 5,
            ..Default::default()
        };
        let (resolved, resolved_utt) = resolve_recall_quotas(
            &retrieval,
            &utt,
            &stats(Some(10.0), Some(10.0), Some(10.0)),
            1600,
        );
        assert_eq!(resolved.l1_retrieve_top_k, 7);
        assert_eq!(resolved.l2_retrieve_top_k, 3);
        assert_eq!(resolved.rag_max_memories, 9);
        assert_eq!(resolved_utt.retrieve_top_k, 5);
    }

    /// 无统计：回退历史值（L1 4 / L2 2 / UTT 3），rag 取和值下限 4→6。
    #[test]
    fn missing_stats_fall_back_to_historical_values() {
        let (resolved, resolved_utt) = resolve_recall_quotas(
            &RetrievalConfig::default(),
            &UttConfig::default(),
            &CandidateStats::default(),
            1600,
        );
        assert_eq!(resolved.l1_retrieve_top_k, 4);
        assert_eq!(resolved.l2_retrieve_top_k, 2);
        assert_eq!(resolved.rag_max_memories, 6);
        assert_eq!(resolved_utt.retrieve_top_k, 3);
    }

    /// 均长为 0（空摘要）按无统计处理，不产生除零。
    #[test]
    fn zero_average_falls_back() {
        let (resolved, _) = resolve_recall_quotas(
            &RetrievalConfig::default(),
            &UttConfig::default(),
            &stats(Some(0.0), Some(0.0), Some(0.0)),
            1600,
        );
        assert_eq!(resolved.l1_retrieve_top_k, 4);
        assert_eq!(resolved.l2_retrieve_top_k, 2);
    }

    /// 上下界钳制：极小预算取下限，极大预算取上限。
    #[test]
    fn estimates_are_clamped_to_bounds() {
        let low = resolve_recall_quotas(
            &RetrievalConfig::default(),
            &UttConfig::default(),
            &stats(Some(1000.0), Some(1000.0), Some(1000.0)),
            10,
        )
        .0;
        assert_eq!(low.l1_retrieve_top_k, 4);
        assert_eq!(low.l2_retrieve_top_k, 4);
        assert_eq!(low.rag_max_memories, 8);

        let high = resolve_recall_quotas(
            &RetrievalConfig::default(),
            &UttConfig::default(),
            &stats(Some(1.0), Some(1.0), Some(1.0)),
            100_000,
        )
        .0;
        assert_eq!(high.l1_retrieve_top_k, 20);
        assert_eq!(high.l2_retrieve_top_k, 20);
        assert_eq!(high.rag_max_memories, 20);
    }

    /// rag_max_memories 显式 0 + 显式分层条数：取和值并钳制。
    #[test]
    fn rag_cap_follows_resolved_layer_quotas() {
        let retrieval = RetrievalConfig {
            l1_retrieve_top_k: 3,
            l2_retrieve_top_k: 3,
            rag_max_memories: 0,
            ..Default::default()
        };
        let (resolved, _) = resolve_recall_quotas(
            &retrieval,
            &UttConfig::default(),
            &CandidateStats::default(),
            1600,
        );
        assert_eq!(resolved.rag_max_memories, 6);
    }
}
