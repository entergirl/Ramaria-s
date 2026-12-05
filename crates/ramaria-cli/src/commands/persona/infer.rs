//! crates/ramaria-cli/src/commands/persona/infer.rs - Ramaria 人格画像强制重跑命令
//!
//! 设计特点:
//! - 复用服务层 `persona_infer` 用例，命令层只做参数转交与结果映射
//! - 两档事件来源：`--all-events` 读全部事件（含已吸收），缺省只读未吸收事件
//! - 不重建消息 / L1 / L2，不标记事件已吸收；只更新画像与证据链
//! - `--json` 信封只含结构化计数与来源，stdout 只输出信封
//! - 空事件按零值汇总返回（提示走 stderr），不做失败退出

use std::sync::Arc;

use anyhow::Context;
use ramaria_service::Engine;

// =========================================================
// 命令入口
// =========================================================

/// 从既有事件强制重跑指定人格的画像层。
///
/// 参数:
/// - `engine`: 服务层引擎引用。
/// - `uid`: 目标人格 uid。
/// - `all_events`: 是否读取该人格全部事件（含已吸收）。
/// - `json`: JSON 信封输出。
pub(super) async fn run(
    engine: &Arc<Engine>,
    uid: String,
    all_events: bool,
    json: bool,
) -> anyhow::Result<()> {
    let outcome = ramaria_service::persona_infer(engine, &uid, all_events)
        .await
        .context("人格画像重跑失败")?;

    if json {
        return crate::json::emit_ok(&serde_json::json!({
            "uid": outcome.uid,
            "events": outcome.events,
            "saved": outcome.saved,
            "updated": outcome.updated,
            "deprecated": outcome.deprecated,
            "source": outcome.source,
            "active_traits": outcome.active_traits,
        }));
    }

    if outcome.events == 0 {
        crate::ui::warn(&outcome.message);
        return Ok(());
    }

    crate::ui::info(&format!(
        "人格 {}：事件 {} 条 → 新增 {} / 更新 {} / 废弃 {}（来源 {}），当前活跃画像 {} 条",
        outcome.uid,
        outcome.events,
        outcome.saved,
        outcome.updated,
        outcome.deprecated,
        outcome.source,
        outcome.active_traits
    ));
    if !outcome.message.is_empty() {
        crate::ui::warn(&outcome.message);
    }
    Ok(())
}
