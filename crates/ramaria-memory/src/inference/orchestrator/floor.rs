//! crates/ramaria-memory/src/inference/orchestrator/floor.rs - 性格标签置信度下限收敛
//!
//! 设计特点:
//! - 每轮 Phase C 置信度更新之后统一收敛：低于下限的条目降为候选，回升到下限的回到生效。
//! - Manual 来源不参与收敛：人工锚点的状态不由证据累积决定。
//! - 只改写状态，不改置信度 / 证据量 / 一致度；单条失败告警跳过。
//! - 只处理 active 与 candidate 两态，废弃与历史条目不复活、不二次改写。

use ramaria_core::{
    RamariaResult,
    traits::StorageBackend,
    types::{TraitSource, TraitStatus},
};
use tracing::warn;

/// 性格标签置信度下限。
///
/// 取值依据:
/// - 按基线工作库（u1-y1 + u10-y1）置信度分布 P25 校准，取 0.022；
///   对照结果见 `docs/dev-3.2/test/v32-m3-profile.md`。
/// - 低于该值的标签视为证据不足，不参与注入与展示。
pub const MIN_TRAIT_CONFIDENCE: f64 = 0.022;

/// 把该人格 active / candidate 条目的状态收敛到置信度下限两侧。
///
/// 流程:
/// 1. 读取该人格全部状态的标签；
/// 2. 只保留 active 与 candidate 两态，`Manual` 来源保持原状态；
/// 3. `confidence < MIN_TRAIT_CONFIDENCE` → `Candidate`；`>=` → `Active`；
/// 4. 状态未变化的条目不写库。
///
/// 参数:
/// - `storage`: 存储后端。
/// - `persona_uid`: 目标人格。
///
/// 返回:
/// - `(active, candidate)`: 收敛后两态的条目数。
pub async fn apply_confidence_floor(
    storage: &dyn StorageBackend,
    persona_uid: &str,
) -> RamariaResult<(usize, usize)> {
    let traits = storage
        .list_traits_by_persona_all_statuses(persona_uid)
        .await?;

    let mut active = 0usize;
    let mut candidate = 0usize;

    for row in &traits {
        if !matches!(row.status, TraitStatus::Active | TraitStatus::Candidate) {
            continue;
        }

        // Manual 锚点保持原状态；其余条目由置信度决定取值
        let target = if row.source == TraitSource::Manual {
            row.status
        } else if row.confidence < MIN_TRAIT_CONFIDENCE {
            TraitStatus::Candidate
        } else {
            TraitStatus::Active
        };

        let effective = if target == row.status {
            target
        } else {
            match storage.update_trait_status(row.id, target).await {
                Ok(()) => target,
                Err(error) => {
                    warn!(
                        trait_id = row.id,
                        error = %error,
                        "置信度下限收敛：状态更新失败（跳过该条）"
                    );
                    row.status
                }
            }
        };

        match effective {
            TraitStatus::Active => active += 1,
            TraitStatus::Candidate => candidate += 1,
            _ => {}
        }
    }

    Ok((active, candidate))
}
