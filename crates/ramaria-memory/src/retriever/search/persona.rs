//! crates/ramaria-memory/src/retriever/search/persona.rs - 融合前 persona 预过滤
//!
//! 设计特点:
//! - 在 RRF 融合之前逐通道剔除其他人格候选，避免其占用通道名次与融合截断名额
//! - 过滤后空通道归一为缺席（None），与未来过滤同一口径
//! - 轨迹只记每个通道前 `top_k` 名内的不匹配候选，避免深位候选刷屏
//! - 只读取 label 的人格归属，不构造摘要、不改动分数

use std::collections::HashMap;

use crate::retriever::helpers::label_persona_uid;
use crate::retriever::{L1DocView, L2DocView};
use crate::rrf::ChannelResult;
use crate::trace::{DropReason, DroppedTrace};

/// 按目标人格逐通道预过滤（融合前完成隔离）。
///
/// 说明:
/// - 只在目标人格存在时调用；无可比人格归属的候选保留（与融合后过滤口径一致）；
/// - 同一 label 命中多个通道时，`PersonaMismatch` 轨迹只记一次，分数取最大值；
/// - 过滤后结果为空的通道置为 `None`，轨迹按缺席记录。
///
/// 参数:
/// - `channels`: 向量 / BM25 / 图谱 / 关键词镜像四个可选通道；
/// - `target`: 目标人格 uid；
/// - `top_k`: 轨迹记录的名次上限（每个通道前 `top_k` 名）；
/// - `l1_docs` / `l2_docs`: 文档视图（解析 label 的人格归属）；
/// - `collect_drops`: 是否采集轨迹（`false` 时不构造丢弃条目）；
/// - `persona_drops`: 追加写入的 `PersonaMismatch` 丢弃清单。
pub(super) fn filter_channel_persona(
    channels: [&mut Option<ChannelResult<String>>; 4],
    target: &str,
    top_k: usize,
    l1_docs: &HashMap<uuid::Uuid, L1DocView>,
    l2_docs: &HashMap<i64, L2DocView>,
    collect_drops: bool,
    persona_drops: &mut Vec<DroppedTrace>,
) {
    for channel in channels {
        let Some(result) = channel.as_mut() else {
            continue;
        };
        let mut kept = Vec::with_capacity(result.results.len());
        for (rank, (label, score)) in std::mem::take(&mut result.results).into_iter().enumerate() {
            let persona = label_persona_uid(&label, l1_docs, l2_docs);
            let mismatch = persona.as_deref().is_some_and(|uid| uid != target);
            if !mismatch {
                kept.push((label, score));
                continue;
            }
            if collect_drops && rank < top_k {
                match persona_drops.iter_mut().find(|d| d.id == label) {
                    Some(existing) => existing.score = existing.score.max(score),
                    None => persona_drops.push(DroppedTrace {
                        id: label.clone(),
                        reason: DropReason::PersonaMismatch,
                        score,
                    }),
                }
            }
        }
        result.results = kept;
        if result.results.is_empty() {
            *channel = None;
        }
    }
}
