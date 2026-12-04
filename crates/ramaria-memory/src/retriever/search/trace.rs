//! crates/ramaria-memory/src/retriever/search/trace.rs - 检索通道轨迹辅助
//!
//! 设计特点:
//! - 把通道结果转换为轨迹条目，只记标识、原始分与名次
//! - 通道缺席或无结果统一记 `active=false`、候选为空
//! - 纯只读转换，不改变通道结果与融合输入

use crate::rrf::ChannelResult;
use crate::trace::{ChannelCandidate, ChannelTrace, TraceChannel};

/// 把通道结果转为轨迹条目。
///
/// 参数:
/// - `channel`: 通道标识；
/// - `channel_result`: 该通道的检索结果（`None` = 通道关闭 / 无结果）。
///
/// 返回:
/// - 通道轨迹；候选按通道原始顺序编号（`rank` 从 1 起），缺席通道 `active=false`。
pub(super) fn channel_trace(
    channel: TraceChannel,
    channel_result: Option<&ChannelResult<String>>,
) -> ChannelTrace {
    match channel_result {
        Some(result) if !result.results.is_empty() => ChannelTrace {
            channel,
            active: true,
            candidates: result
                .results
                .iter()
                .enumerate()
                .map(|(index, (id, raw_score))| ChannelCandidate {
                    id: id.clone(),
                    raw_score: *raw_score,
                    rank: index + 1,
                })
                .collect(),
        },
        _ => ChannelTrace {
            channel,
            active: false,
            candidates: Vec::new(),
        },
    }
}
