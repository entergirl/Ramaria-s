//! crates/ramaria-service/src/persona/infer.rs - Ramaria 人格画像强制重跑用例
//!
//! 设计特点:
//! - 复用 L3 推断主流程（Phase A→B→C），只改变事件来源与吸收/快照策略，不复制推断实现
//! - 两档事件来源：全部事件（含已吸收）与未吸收事件，由调用方显式选择
//! - 强制重跑不标记事件吸收、不写分布快照，画像以外的记忆状态保持不变
//! - 空事件返回零值汇总与提示文案（非错误），与重生成用例的"不失败"口径一致
//! - 活跃画像计数只统计 `Active` 状态，按 persona_uid 隔离

use ramaria_core::error::{RamariaError, RamariaResult};
use ramaria_core::privacy::mask_id;
use ramaria_core::types::TraitStatus;
use ramaria_memory::inference::PhaseBSource;

use crate::engine::Engine;

// =========================================================
// 结果类型
// =========================================================

/// 人格画像强制重跑结果（供宿主构造文本提示与 JSON 信封）。
///
/// 字段约定:
/// - `events`: 本轮参与推断的事件条数（空事件或推断未完成时为 0）；
/// - `saved` / `updated` / `deprecated`: Phase B 的三类写入计数；
/// - `source`: 推断来源（`LlmInference` / `MockFallback`；无结果为 `None`）；
/// - `active_traits`: 重跑后该人格的活跃画像条数；
/// - `message`: 面向用户的提示文案（正常完成为空串）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonaInferOutcome {
    pub uid: String,
    pub events: usize,
    pub saved: usize,
    pub updated: usize,
    pub deprecated: usize,
    pub source: String,
    pub active_traits: usize,
    pub message: String,
}

// =========================================================
// 强制重跑用例
// =========================================================

/// 从既有事件强制重跑人格画像层（Phase A→B→C）。
///
/// 参数:
/// - `engine`: 服务层引擎。
/// - `uid`: 目标人格 UID。
/// - `all_events`: `true` 读取该人格全部事件（含已吸收）；`false` 只读未吸收事件。
///
/// 返回:
/// - 写入计数、推断来源与重跑后的活跃画像条数；空事件返回零值汇总与提示文案；
/// - UID 为空或人格不存在返回 `Validation` 错误。
///
/// 说明:
/// - 两种模式都不改变事件的吸收状态：全部事件模式不吸收；未吸收模式只读未吸收事件，
///   跑完同样不吸收（手动命令不改变调度口径下的待处理集合）；
/// - 不重建消息 / L1 / L2，只更新画像（traits 与证据链）。
pub async fn persona_infer(
    engine: &Engine,
    uid: &str,
    all_events: bool,
) -> RamariaResult<PersonaInferOutcome> {
    if uid.trim().is_empty() {
        return Err(RamariaError::validation("人格 UID 不能为空"));
    }

    let storage = engine.storage_ref().as_ref();
    if storage.get_persona_by_uid(uid).await?.is_none() {
        return Err(RamariaError::validation(format!("人格不存在: uid={uid}")));
    }

    tracing::info!(
        persona_uid = %mask_id(uid),
        all_events,
        "强制重跑人格画像"
    );

    let summary = if all_events {
        crate::lifecycle::l2_l3::run_l3_full(engine, uid).await
    } else {
        // 手动重跑沿用未吸收事件来源，但以不吸收方式执行：命令不能改变事件状态。
        let events = storage.list_unabsorbed_events(uid).await?;
        if events.is_empty() {
            None
        } else {
            crate::lifecycle::l2_l3::run_l3_inference_with_events(engine, uid, &events, false).await
        }
    };

    let Some(summary) = summary else {
        // 事件为空与推断未完成都返回零值汇总；用提示文案区分，不向调用方抛错。
        let event_count = storage.count_events_by_persona(uid).await? as usize;
        let message = if all_events {
            if event_count == 0 {
                "该人格没有可用于推断的事件".to_string()
            } else {
                "L3 推断未完成（Phase B 推断失败）".to_string()
            }
        } else {
            "该人格没有未吸收事件可用于推断".to_string()
        };
        return Ok(PersonaInferOutcome {
            uid: uid.to_string(),
            events: 0,
            saved: 0,
            updated: 0,
            deprecated: 0,
            source: source_label(None),
            active_traits: count_active_traits(engine, uid).await?,
            message,
        });
    };

    Ok(PersonaInferOutcome {
        uid: uid.to_string(),
        events: summary.events_in,
        saved: summary.traits_saved,
        updated: summary.traits_updated,
        deprecated: summary.traits_deprecated,
        source: source_label(summary.source),
        active_traits: count_active_traits(engine, uid).await?,
        message: String::new(),
    })
}

/// 统计目标人格当前活跃画像条数（按 `Active` 状态过滤，按 persona_uid 隔离）。
async fn count_active_traits(engine: &Engine, uid: &str) -> RamariaResult<usize> {
    let traits = engine
        .storage_ref()
        .as_ref()
        .list_traits_by_persona(uid)
        .await?;
    Ok(traits
        .iter()
        .filter(|t| t.status == TraitStatus::Active)
        .count())
}

/// 推断来源的对外标签（与 `PhaseBSource` 的枚举名一致；无结果为 `None`）。
fn source_label(source: Option<PhaseBSource>) -> String {
    match source {
        Some(PhaseBSource::LlmInference) => "LlmInference".to_string(),
        Some(PhaseBSource::MockFallback) => "MockFallback".to_string(),
        None => "None".to_string(),
    }
}
