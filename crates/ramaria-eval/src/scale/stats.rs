//! crates/ramaria-eval/src/scale/stats.rs - 规模测量分位数
//!
//! 设计特点:
//! - 最近秩（nearest-rank）口径：排序后 index = ceil(p * n) - 1
//! - n = 1 时直接返回该值，n = 0 返回 None
//! - 只接受 0 < p <= 1，调用方传固定分位，不做非法值兜底

/// 最近秩分位数。
///
/// 参数:
/// - `values`: 原始样本（不要求有序，内部排序）；
/// - `p`: 分位点，取值 (0, 1]。
///
/// 返回:
/// - 有样本且 `p` 合法时返回对应样本值；
/// - 空样本或 `p` 越界时返回 `None`。
pub fn percentile(values: &[u64], p: f64) -> Option<u64> {
    if values.is_empty() || !(0.0 < p && p <= 1.0) {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let n = sorted.len();
    let rank = (p * n as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(n - 1);
    Some(sorted[index])
}
