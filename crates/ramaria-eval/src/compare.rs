//! crates/ramaria-eval/src/compare.rs - Ramaria 评测逐题配对比较
//!
//! 设计特点:
//! - 条件键取 (档位, 管线, 预算)，只比较两侧都判出分且题号有交集的题
//! - 差值方向固定为左减右，区间与 p 值复用报告统计原语，同一输入逐字节一致
//! - 缺项分四态记录：未执行、无共同题、判分未启用、产物缺失；不填零也不伪造
//! - 条件池与逐题判分解析复用报告装载，不复制产物格式
//! - 产物先写临时文件再改名，JSON 与 Markdown 同名同目录

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use ramaria_core::error::{RamariaError, RamariaResult};
use serde::{Deserialize, Serialize};

use crate::report::{
    ConditionKey, LoadedRun, Pool, RatioMap, RunRole, build_pool, fixed, load_run, p_value, paired,
};
use crate::score::JudgeStatus;
use crate::stats::bh_fdr_adjust;

#[cfg(test)]
mod tests;

/// 缺省输出目录名（左侧运行根下）。
pub const COMPARE_DIR: &str = "compare";

/// 比较产物类型标识。
pub const COMPARE_ARTIFACT_KIND: &str = "ramaria_eval_compare";

/// 比较产物自身的 schema 版本。
pub const COMPARE_SCHEMA_VERSION: u32 = 1;

// =========================================================
// 选项与结果
// =========================================================

/// 比较选项。
///
/// 字段约定:
/// - `left` / `right`: 运行标识，也可直接给运行根目录路径；
/// - `output`: 产物输出目录；缺省为左侧运行根下的 [`COMPARE_DIR`]；
/// - `ignore_budget`: 忽略预算差异，按 `(档位, 管线)` 配对（调参预算轴用）；
///   同档同管线两侧各只能有一个预算条件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareOptions {
    pub left: String,
    pub right: String,
    pub output: Option<PathBuf>,
    pub ignore_budget: bool,
}

/// 比较生成结果。
///
/// 字段约定:
/// - `left_run_id` / `right_run_id`: 两次运行的标识；
/// - `dir` / `json` / `markdown`: 输出目录与两份产物路径；
/// - `conditions` / `compared` / `missing`: 条件总数、可比数与缺项数。
#[derive(Debug)]
pub struct CompareOutcome {
    pub left_run_id: String,
    pub right_run_id: String,
    pub dir: PathBuf,
    pub json: PathBuf,
    pub markdown: PathBuf,
    pub conditions: usize,
    pub compared: usize,
    pub missing: usize,
}

impl CompareOutcome {
    /// 渲染为人读摘要（运行对 + 路径 + 计数）。
    pub fn render(&self) -> String {
        format!(
            "比较 {} vs {} 完成:\n  产物: {}\n  条件: {} / 可比: {} / 缺项: {}\n",
            self.left_run_id,
            self.right_run_id,
            self.dir.display(),
            self.conditions,
            self.compared,
            self.missing
        )
    }
}

// =========================================================
// 产物结构
// =========================================================

/// 一次比较的完整产物。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompareArtifact {
    pub artifact_kind: String,
    pub schema_version: u32,
    pub left: CompareRunRef,
    pub right: CompareRunRef,
    pub conditions: Vec<ConditionCompare>,
    pub missing: Vec<CompareMissing>,
}

/// 参与比较的一次运行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompareRunRef {
    pub run_id: String,
    pub root: String,
}

/// 一个条件的比较结果。
///
/// 字段约定:
/// - `status`: 比较状态；
/// - `left_condition_id` / `right_condition_id`: 两侧命中的条件标识；
/// - `n`: 配对题数；
/// - `left_mean` / `right_mean` / `mean_diff`: 共同题上的两侧均值与差值（左减右）；
/// - `ci_low` / `ci_high`: 差值 95% bootstrap 区间；
/// - `effect_dz` / `p_value` / `p_adjusted`: 效应量、Wilcoxon 双尾 p 与 BH 校正值。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConditionCompare {
    pub tier: String,
    pub pipeline: String,
    pub budget_chars: u32,
    pub status: CompareStatus,
    pub left_condition_id: Option<String>,
    pub right_condition_id: Option<String>,
    pub n: usize,
    pub left_mean: Option<f64>,
    pub right_mean: Option<f64>,
    pub mean_diff: Option<f64>,
    pub ci_low: Option<f64>,
    pub ci_high: Option<f64>,
    pub effect_dz: Option<f64>,
    pub p_value: Option<f64>,
    pub p_adjusted: Option<f64>,
}

/// 条件比较状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareStatus {
    /// 两侧都有有效判分且至少一题配对
    Compared,
    /// 条件只在一侧出现
    NotRun,
    /// 两侧条件都在，但没有共同题
    NotPaired,
    /// 判分未启用，无法做 rubric 配对
    Unsupported,
}

impl CompareStatus {
    /// 稳定小写标识。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Compared => "compared",
            Self::NotRun => "not_run",
            Self::NotPaired => "not_paired",
            Self::Unsupported => "unsupported",
        }
    }
}

/// 一条比较缺项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompareMissing {
    pub kind: CompareMissingKind,
    pub side: String,
    pub condition: Option<String>,
    pub detail: String,
}

/// 比较缺项类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareMissingKind {
    /// 条件只在一侧出现
    NotRun,
    /// 两侧无共同题
    NotPaired,
    /// 判分未启用
    Unsupported,
    /// 产物缺失或不可读
    Failed,
}

impl CompareMissingKind {
    /// 稳定小写标识。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NotRun => "not_run",
            Self::NotPaired => "not_paired",
            Self::Unsupported => "unsupported",
            Self::Failed => "failed",
        }
    }
}

// =========================================================
// 入口
// =========================================================

/// 对两次已判分运行做逐题配对比较。
///
/// 参数:
/// - `cwd`: 当前工作目录（解析相对运行 id 用）；
/// - `options`: 左右运行与输出目录。
///
/// 返回:
/// - 成功时把 `{left}-vs-{right}.json` 与同名 `.md` 写到输出目录；
/// - 任一侧运行目录不存在、判分产物损坏返回 `Validation`；
/// - 缺产物或条件只在一侧时降级并记缺项，不中止。
pub fn run(cwd: &Path, options: CompareOptions) -> RamariaResult<CompareOutcome> {
    let left_root = resolve_root(cwd, &options.left, "左侧")?;
    let right_root = resolve_root(cwd, &options.right, "右侧")?;

    let mut left_missing = Vec::new();
    let mut right_missing = Vec::new();
    let left = load_run(&left_root, RunRole::Primary, &mut left_missing)?;
    let right = load_run(&right_root, RunRole::Compare, &mut right_missing)?;

    let mut left_pool = build_pool(&[&left]);
    let mut right_pool = build_pool(&[&right]);
    if options.ignore_budget {
        left_pool = collapse_budget(&left_pool, "左侧")?;
        right_pool = collapse_budget(&right_pool, "右侧")?;
    }
    let left_unsupported = judge_disabled(&left);
    let right_unsupported = judge_disabled(&right);
    let (conditions, mut missing) =
        compare_pools(&left_pool, &right_pool, left_unsupported, right_unsupported);
    if conditions.is_empty() && (left_unsupported || right_unsupported) {
        missing.push(CompareMissing {
            kind: CompareMissingKind::Unsupported,
            side: unsupported_side(left_unsupported, right_unsupported).to_string(),
            condition: None,
            detail: "判分未启用，两侧均无逐题得分可配对".to_string(),
        });
    }
    missing.extend(load_missing(left_missing, "left"));
    missing.extend(load_missing(right_missing, "right"));
    let compared = conditions
        .iter()
        .filter(|row| row.status == CompareStatus::Compared)
        .count();

    let artifact = CompareArtifact {
        artifact_kind: COMPARE_ARTIFACT_KIND.to_string(),
        schema_version: COMPARE_SCHEMA_VERSION,
        left: run_ref(&left),
        right: run_ref(&right),
        conditions,
        missing,
    };

    let out_dir = options
        .output
        .unwrap_or_else(|| left_root.join(COMPARE_DIR));
    let base = format!("{}-vs-{}", left.run_id, right.run_id);
    let json_body =
        serde_json::to_string_pretty(&artifact).map_err(|error| RamariaError::Serialization {
            context: format!("序列化比较产物失败: {base}"),
            source: Some(Box::new(error)),
            trace_id: None,
        })?;
    let json =
        crate::score::write_atomic(&out_dir, &format!("{base}.json"), &format!("{json_body}\n"))?;
    let markdown =
        crate::score::write_atomic(&out_dir, &format!("{base}.md"), &render_markdown(&artifact))?;

    Ok(CompareOutcome {
        left_run_id: artifact.left.run_id.clone(),
        right_run_id: artifact.right.run_id.clone(),
        dir: out_dir,
        json,
        markdown,
        conditions: artifact.conditions.len(),
        compared,
        missing: artifact.missing.len(),
    })
}

/// 解析并校验一次运行根。
fn resolve_root(cwd: &Path, run_id: &str, side: &str) -> RamariaResult<PathBuf> {
    let root = crate::score::resolve_run_root(cwd, run_id);
    if !root.is_dir() {
        return Err(RamariaError::validation(format!(
            "{side}运行目录不存在: {}（请确认运行 id）",
            root.display()
        )));
    }
    Ok(root)
}

/// 运行摘要。
fn run_ref(run: &LoadedRun) -> CompareRunRef {
    CompareRunRef {
        run_id: run.run_id.clone(),
        root: run.root.to_string_lossy().to_string(),
    }
}

/// 判分是否未启用（只产出确定性指标）。
fn judge_disabled(run: &LoadedRun) -> bool {
    run.score
        .as_ref()
        .is_some_and(|score| matches!(score.judge, JudgeStatus::Disabled))
}

/// 折叠预算键：按 `(档位, 管线)` 保留唯一条件，预算统一记为 0。
///
/// 说明:
/// - 调参预算轴两侧各只有一个预算条件，折叠后可跨预算配对；
/// - 同档同管线出现多个预算时报错，避免静默选错条件；
/// - 原始条件标识保留在 `left_condition_id` / `right_condition_id` 中。
fn collapse_budget(pool: &Pool, side: &str) -> RamariaResult<Pool> {
    let mut out = Pool::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for ((tier, pipeline, _budget_chars), series) in pool {
        let key = (tier.clone(), pipeline.clone());
        if !seen.insert(key.clone()) {
            return Err(RamariaError::validation(format!(
                "{side}同档同管线存在多个预算条件: {tier}/{pipeline}（忽略预算配对要求每侧仅一个预算）"
            )));
        }
        out.insert(
            (tier.clone(), pipeline.clone(), 0),
            crate::report::Series {
                condition_id: series.condition_id.clone(),
                ratios: series.ratios.clone(),
            },
        );
    }
    Ok(out)
}

/// 装载缺项转比较缺项。
fn load_missing(facts: Vec<crate::report::MissingFact>, side: &str) -> Vec<CompareMissing> {
    facts
        .into_iter()
        .map(|fact| {
            let condition = (fact.scope != "report").then(|| fact.scope.clone());
            CompareMissing {
                kind: match fact.kind {
                    crate::report::MissingKind::NotRun => CompareMissingKind::NotRun,
                    crate::report::MissingKind::Unsupported => CompareMissingKind::Unsupported,
                    crate::report::MissingKind::Failed => CompareMissingKind::Failed,
                },
                side: side.to_string(),
                condition,
                detail: fact.detail,
            }
        })
        .collect()
}

// =========================================================
// 条件比较
// =========================================================

/// 按条件键取并集逐条比较，并对可比条件做 BH-FDR 校正。
///
/// 参数:
/// - `left` / `right`: 两次运行的条件池（同一条件只保留一份逐题得分率）；
/// - `left_unsupported` / `right_unsupported`: 该侧判分是否未启用。
///
/// 返回:
/// - 按条件键升序排列的比较行与对应缺项；
/// - 只在一侧出现的条件记 `not_run`，无共同题记 `not_paired`，
///   判分未启用记 `unsupported`；三者都不填零。
fn compare_pools(
    left: &Pool,
    right: &Pool,
    left_unsupported: bool,
    right_unsupported: bool,
) -> (Vec<ConditionCompare>, Vec<CompareMissing>) {
    let keys: BTreeSet<ConditionKey> = left.keys().chain(right.keys()).cloned().collect();
    let mut rows = Vec::with_capacity(keys.len());
    let mut missing = Vec::new();

    for key in keys {
        let (tier, pipeline, budget_chars) = key;
        let label = if budget_chars == 0 {
            format!("{tier}/{pipeline}（跨预算）")
        } else {
            format!("{tier}/{pipeline}/{budget_chars}")
        };
        let left_series = left.get(&(tier.clone(), pipeline.clone(), budget_chars));
        let right_series = right.get(&(tier.clone(), pipeline.clone(), budget_chars));
        let mut row = ConditionCompare {
            tier,
            pipeline,
            budget_chars,
            status: CompareStatus::NotRun,
            left_condition_id: left_series.map(|series| series.condition_id.clone()),
            right_condition_id: right_series.map(|series| series.condition_id.clone()),
            n: 0,
            left_mean: None,
            right_mean: None,
            mean_diff: None,
            ci_low: None,
            ci_high: None,
            effect_dz: None,
            p_value: None,
            p_adjusted: None,
        };

        if left_unsupported || right_unsupported {
            row.status = CompareStatus::Unsupported;
            missing.push(CompareMissing {
                kind: CompareMissingKind::Unsupported,
                side: unsupported_side(left_unsupported, right_unsupported).to_string(),
                condition: Some(label),
                detail: "判分未启用，条件不参与 rubric 配对".to_string(),
            });
        } else {
            match (left_series, right_series) {
                (None, _) => {
                    row.status = CompareStatus::NotRun;
                    missing.push(CompareMissing {
                        kind: CompareMissingKind::NotRun,
                        side: "left".to_string(),
                        condition: Some(label),
                        detail: "左侧缺少该条件".to_string(),
                    });
                }
                (_, None) => {
                    row.status = CompareStatus::NotRun;
                    missing.push(CompareMissing {
                        kind: CompareMissingKind::NotRun,
                        side: "right".to_string(),
                        condition: Some(label),
                        detail: "右侧缺少该条件".to_string(),
                    });
                }
                (Some(left_series), Some(right_series)) => {
                    fill_compared(&mut row, left_series, right_series);
                    if row.status == CompareStatus::NotPaired {
                        missing.push(CompareMissing {
                            kind: CompareMissingKind::NotPaired,
                            side: "both".to_string(),
                            condition: Some(label),
                            detail: "两侧没有共同题".to_string(),
                        });
                    }
                }
            }
        }
        rows.push(row);
    }

    let tested: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.status == CompareStatus::Compared)
        .map(|(index, _)| index)
        .collect();
    let p_values: Vec<f64> = tested
        .iter()
        .map(|index| rows[*index].p_value.unwrap_or(1.0))
        .collect();
    for (index, adjusted) in tested.iter().zip(bh_fdr_adjust(&p_values)) {
        rows[*index].p_adjusted = Some(adjusted);
    }

    (rows, missing)
}

/// 两侧条件都在时补统计量；无共同题记 `not_paired`。
fn fill_compared(
    row: &mut ConditionCompare,
    left: &crate::report::Series,
    right: &crate::report::Series,
) {
    if shared_questions(&left.ratios, &right.ratios) == 0 {
        row.status = CompareStatus::NotPaired;
        return;
    }
    let stats = paired(&left.ratios, &right.ratios);
    let (left_mean, right_mean) = paired_means(&left.ratios, &right.ratios);
    row.status = CompareStatus::Compared;
    row.n = stats.n;
    row.left_mean = Some(left_mean);
    row.right_mean = Some(right_mean);
    row.mean_diff = stats.mean;
    row.ci_low = stats.ci.map(|(low, _)| low);
    row.ci_high = stats.ci.map(|(_, high)| high);
    row.effect_dz = stats.dz;
    row.p_value = stats.p;
}

/// 两侧题号交集大小。
fn shared_questions(left: &RatioMap, right: &RatioMap) -> usize {
    left.keys()
        .filter(|question| right.contains_key(*question))
        .count()
}

/// 共同题上的两侧均值。
///
/// 说明: 与 [`paired`] 取同一交集；调用前已保证交集非空。
fn paired_means(left: &RatioMap, right: &RatioMap) -> (f64, f64) {
    let mut left_sum = 0.0;
    let mut right_sum = 0.0;
    let mut count = 0usize;
    for (question, value) in left {
        if let Some(other) = right.get(question) {
            left_sum += value;
            right_sum += other;
            count += 1;
        }
    }
    let count = count as f64;
    (left_sum / count, right_sum / count)
}

/// 判分未启用的一侧（两侧都未启用时记 both）。
fn unsupported_side(left: bool, right: bool) -> &'static str {
    match (left, right) {
        (true, true) => "both",
        (true, false) => "left",
        _ => "right",
    }
}

// =========================================================
// 人读摘要
// =========================================================

/// 渲染 Markdown 摘要。
fn render_markdown(artifact: &CompareArtifact) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "# 运行配对比较\n");
    let _ = writeln!(
        output,
        "- 左: {}（{}）",
        artifact.left.run_id, artifact.left.root
    );
    let _ = writeln!(
        output,
        "- 右: {}（{}）",
        artifact.right.run_id, artifact.right.root
    );
    let _ = writeln!(
        output,
        "- 差值方向: 左减右；区间为配对 bootstrap 95% CI，p_adj 为 BH-FDR 校正\n"
    );
    let _ = writeln!(
        output,
        "| 条件 | n | 左均值 | 右均值 | 差值 | 95% CI | p | p_adj |"
    );
    let _ = writeln!(output, "|---|---:|---:|---:|---:|---|---:|---:|");
    for row in &artifact.conditions {
        let compared = row.status == CompareStatus::Compared;
        let n = if compared {
            row.n.to_string()
        } else {
            "-".to_string()
        };
        let _ = writeln!(
            output,
            "| {} | {n} | {} | {} | {} | {} | {} | {} |",
            condition_label(row),
            mean_cell(row.left_mean, compared),
            mean_cell(row.right_mean, compared),
            mean_cell(row.mean_diff, compared),
            ci_cell(row, compared),
            p_cell(row.p_value, compared),
            p_cell(row.p_adjusted, compared),
        );
    }

    let _ = writeln!(output, "\n## 缺项\n");
    if artifact.missing.is_empty() {
        let _ = writeln!(output, "无");
    }
    for entry in &artifact.missing {
        let condition = entry
            .condition
            .as_deref()
            .map(|condition| format!("{condition}: "))
            .unwrap_or_default();
        let _ = writeln!(
            output,
            "- [{}] {} — {condition}{}",
            entry.kind.as_str(),
            entry.side,
            entry.detail
        );
    }
    output
}

/// 条件单元格；非可比条件附状态。
fn condition_label(row: &ConditionCompare) -> String {
    let base = format!("{}/{}/{}", row.tier, row.pipeline, row.budget_chars);
    match row.status {
        CompareStatus::Compared => base,
        status => format!("{base}（{}）", status.as_str()),
    }
}

/// 均值或差值单元格。
fn mean_cell(value: Option<f64>, compared: bool) -> String {
    if compared {
        fixed(value, 3)
    } else {
        "-".to_string()
    }
}

/// 置信区间单元格。
fn ci_cell(row: &ConditionCompare, compared: bool) -> String {
    match (compared, row.ci_low, row.ci_high) {
        (true, Some(low), Some(high)) => {
            format!("[{}, {}]", fixed(Some(low), 3), fixed(Some(high), 3))
        }
        _ => "-".to_string(),
    }
}

/// p 值单元格（p 与 p_adj 同口径）。
fn p_cell(value: Option<f64>, compared: bool) -> String {
    if compared {
        p_value(value)
    } else {
        "-".to_string()
    }
}
