//! crates/ramaria-eval/src/l2_rerun/report.rs - 重跑取证产物渲染
//!
//! 设计特点:
//! - JSON 按结构体字段直出，缺失值保持 `null`
//! - Markdown 固定顺序：条件、计数三列、零产量、confidence、级联、说明
//! - 空值统一写“未取证”，不使用 N/A
//! - 渲染纯函数，不做格式化以外的计算

use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;

use super::stats::{ConfidenceSplit, L2Counts, L2Delta};

/// 重跑条件。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct L2RerunConditions {
    pub app_version: String,
    pub os: String,
    pub config_sha256: Option<String>,
    pub work_db_mode: String,
    pub model_category: String,
    pub persona_sha8: String,
    pub started_at: String,
    pub finished_at: String,
    pub source_schema_version: Option<i64>,
}

/// 重跑前状态。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct L2Before {
    pub counts: L2Counts,
    pub personality_traits: i64,
    pub event_relations: i64,
}

/// 重跑后状态。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct L2After {
    pub counts: L2Counts,
    pub event_relations: i64,
}

/// 零产量 L1 变化。
///
/// 字段约定:
/// - `before_zero_yield` / `after_zero_yield`: 重跑前后未吸收 L1 条数；
/// - `recovered`: `before - after`，转为有事件的条数（可能为负）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ZeroYieldChange {
    pub before_zero_yield: i64,
    pub after_zero_yield: i64,
    pub recovered: i64,
}

impl ZeroYieldChange {
    /// 由前后计数计算零产量变化。
    pub fn between(before: &L2Counts, after: &L2Counts) -> Self {
        Self {
            before_zero_yield: before.l1_zero_yield,
            after_zero_yield: after.l1_zero_yield,
            recovered: before.l1_zero_yield - after.l1_zero_yield,
        }
    }
}

/// 级联运行计数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CascadeCounts {
    pub l1_consumed: usize,
    pub l2_events: usize,
    pub l3_traits: usize,
}

impl CascadeCounts {
    /// 由一次级联结果构造计数。
    pub fn from_outcome(outcome: &ramaria_service::CascadeOutcome) -> Self {
        Self {
            l1_consumed: outcome.l1_consumed,
            l2_events: outcome.l2_events,
            l3_traits: outcome.l3_traits,
        }
    }
}

/// 分批运行信息。
///
/// 字段约定:
/// - `mode`: `l1-count` / `session` / `all`；
/// - `batch_size`: 固定条数口径的计划条数；按会话或一次全量时为 `null`；
/// - `batches`: 实际批数；
/// - `max_batch_l1`: 实际最大批大小；
/// - `per_batch_events`: 逐批新建事件数（只含计数，不含文本）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BatchingReport {
    pub mode: String,
    pub batch_size: Option<u32>,
    pub batches: usize,
    pub max_batch_l1: usize,
    pub per_batch_events: Vec<usize>,
}

/// 一次重跑取证的完整产物。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct L2RerunReport {
    pub kind: String,
    pub schema_version: u32,
    pub generated_at: String,
    /// 档位名（目标目录名 / 文件名去扩展名）。
    #[serde(skip)]
    pub label: String,
    pub conditions: L2RerunConditions,
    pub before: L2Before,
    pub after: L2After,
    pub delta: L2Delta,
    pub zero_yield: ZeroYieldChange,
    pub confidence: ConfidenceSplit,
    pub cascade: CascadeCounts,
    /// 分批运行信息。
    pub batching: BatchingReport,
    pub notes: Vec<String>,
    /// 产物目录（不序列化）。
    #[serde(skip)]
    pub dir: std::path::PathBuf,
}

impl L2RerunReport {
    /// 产物目录。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 序列化为 JSON 文本（带换行）。
    pub fn to_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).unwrap_or_else(|_| String::from("{}"));
        text.push('\n');
        text
    }

    /// 终端单行摘要：前后事件数、零产量变化、分批信息与产物目录。
    pub fn summary(&self) -> String {
        let base = format!(
            "l2-rerun {}: events before={} after={} zero-yield before={} after={} recovered={}",
            self.label,
            self.before.counts.events,
            self.after.counts.events,
            self.zero_yield.before_zero_yield,
            self.zero_yield.after_zero_yield,
            self.zero_yield.recovered
        );
        format!(
            "{} mode={} batches={} max_batch_l1={} events_total={} -> {}",
            base,
            self.batching.mode,
            self.batching.batches,
            self.batching.max_batch_l1,
            self.after.counts.events,
            self.dir.display()
        )
    }

    /// 序列化为 Markdown 文本。
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        let conditions = &self.conditions;
        let before = &self.before;
        let after = &self.after;
        let delta = &self.delta;

        let _ = writeln!(out, "# {} L2 事件重跑取证", self.label);
        out.push('\n');

        out.push_str("## 条件\n\n");
        out.push_str("| 项 | 值 |\n| --- | --- |\n");
        row(&mut out, "app_version", &conditions.app_version);
        row(&mut out, "os", &conditions.os);
        row(
            &mut out,
            "config_sha256",
            &opt(conditions.config_sha256.as_deref()),
        );
        row(&mut out, "work_db_mode", &conditions.work_db_mode);
        row(&mut out, "model_category", &conditions.model_category);
        row(&mut out, "persona_sha8", &conditions.persona_sha8);
        row(&mut out, "started_at", &conditions.started_at);
        row(&mut out, "finished_at", &conditions.finished_at);
        row(
            &mut out,
            "source_schema_version",
            &opt(conditions.source_schema_version),
        );

        out.push_str("\n## 计数\n\n");
        out.push_str("| 项 | before | after | delta |\n| --- | --- | --- | --- |\n");
        count_row(
            &mut out,
            "memory_l1",
            before.counts.l1_total,
            after.counts.l1_total,
            delta.l1_total,
        );
        count_row(
            &mut out,
            "l1_absorbed",
            before.counts.l1_absorbed,
            after.counts.l1_absorbed,
            delta.l1_absorbed,
        );
        count_row(
            &mut out,
            "l1_zero_yield",
            before.counts.l1_zero_yield,
            after.counts.l1_zero_yield,
            delta.l1_zero_yield,
        );
        count_row(
            &mut out,
            "memory_events",
            before.counts.events,
            after.counts.events,
            delta.events,
        );
        count_row(
            &mut out,
            "event_sources",
            before.counts.event_sources,
            after.counts.event_sources,
            delta.event_sources,
        );

        out.push_str("\n## 零产量 L1\n\n");
        out.push_str("| 项 | 值 |\n| --- | --- |\n");
        row(
            &mut out,
            "before_zero_yield",
            &self.zero_yield.before_zero_yield.to_string(),
        );
        row(
            &mut out,
            "after_zero_yield",
            &self.zero_yield.after_zero_yield.to_string(),
        );
        row(
            &mut out,
            "recovered",
            &self.zero_yield.recovered.to_string(),
        );

        out.push_str("\n## 事件 confidence\n\n");
        out.push_str("| 区间 | 条数 |\n| --- | --- |\n");
        let _ = writeln!(
            out,
            "| >= {} | {} |",
            self.confidence.threshold, self.confidence.ge_threshold
        );
        let _ = writeln!(
            out,
            "| < {} | {} |",
            self.confidence.threshold, self.confidence.lt_threshold
        );

        out.push_str("\n## 级联\n\n");
        out.push_str("| 项 | 值 |\n| --- | --- |\n");
        row(
            &mut out,
            "l1_consumed",
            &self.cascade.l1_consumed.to_string(),
        );
        row(&mut out, "l2_events", &self.cascade.l2_events.to_string());
        row(&mut out, "l3_traits", &self.cascade.l3_traits.to_string());
        row(
            &mut out,
            "before_event_relations",
            &before.event_relations.to_string(),
        );
        row(
            &mut out,
            "after_event_relations",
            &after.event_relations.to_string(),
        );
        row(
            &mut out,
            "before_personality_traits",
            &before.personality_traits.to_string(),
        );

        out.push_str("\n## 分批\n\n");
        out.push_str("| 项 | 值 |\n| --- | --- |\n");
        row(&mut out, "mode", &self.batching.mode);
        row(&mut out, "batch_size", &opt(self.batching.batch_size));
        row(&mut out, "batches", &self.batching.batches.to_string());
        row(
            &mut out,
            "max_batch_l1",
            &self.batching.max_batch_l1.to_string(),
        );
        row(
            &mut out,
            "per_batch_events",
            &series(&self.batching.per_batch_events),
        );

        out.push_str("\n## 说明\n\n");
        for note in &self.notes {
            let _ = writeln!(out, "- {note}");
        }
        out
    }
}

/// 追加一行两列表格。
fn row(out: &mut String, key: &str, value: &str) {
    let _ = writeln!(out, "| {key} | {value} |");
}

/// 追加一行计数四列表格。
fn count_row(out: &mut String, key: &str, before: i64, after: i64, delta: i64) {
    let _ = writeln!(out, "| {key} | {before} | {after} | {delta} |");
}

/// 可选值渲染：缺项写“未取证”。
fn opt<T: std::fmt::Display>(value: Option<T>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "未取证".to_string())
}

/// 计数序列渲染：空序列写“未取证”，否则以斜杠分隔。
fn series(values: &[usize]) -> String {
    if values.is_empty() {
        return "未取证".to_string();
    }
    values
        .iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join(" / ")
}
