//! crates/ramaria-eval/src/run/frozen.rs - Ramaria 评测可答题集冻结
//!
//! 设计特点:
//! - 只读运行产物：从 `items.jsonl` 的 gold 消息判定可答性，不重读语料
//! - 同一题在多个管线 / 多个运行出现时按 gold 是否为空收敛，冲突即报错
//! - 题集哈希按字典序题号逐行 SHA-256，命令可复算一致
//! - 冻结文件与运行产物解耦：写入 `.eval/frozen/`，`--check` 只核对不写盘
//! - 语料身份（名称 / 版本 / 摘要）取自逐题条件行，跨运行必须一致

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ramaria_core::error::{RamariaError, RamariaResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::matrix::RunMatrix;
use super::workspace::{ITEMS_FILE, tier_slug};

#[cfg(test)]
mod tests;

/// 冻结题集产物类型标识。
pub const FROZEN_ARTIFACT_KIND: &str = "ramaria_eval_frozen_questions";

/// 冻结题集产物自身的 schema 版本。
pub const FROZEN_SCHEMA_VERSION: u32 = 1;

/// 冻结文件目录（相对当前工作目录）。
const FROZEN_DIR: &str = ".eval/frozen";

// =========================================================
// 产物结构
// =========================================================

/// 单个档位的冻结可答题集。
///
/// 字段约定:
/// - `corpus` / `corpus_version` / `corpus_sha256`: 生成这些题目的语料身份；
/// - `tier`: 档位标识；
/// - `question_sample`: 该运行的每档抽样题数（旧产物缺失时为 `None`）；
/// - `total` / `answerable`: 抽样总数与其中 `gold_count > 0` 的题数；
/// - `question_ids`: 可答题号（字典序，冻结集合本身）；
/// - `question_set_sha256`: 题号逐行拼接后的 SHA-256。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenQuestions {
    pub artifact_kind: String,
    pub schema_version: u32,
    pub corpus: String,
    pub corpus_version: String,
    pub corpus_sha256: String,
    pub tier: String,
    pub question_sample: Option<usize>,
    pub total: usize,
    pub answerable: usize,
    pub question_ids: Vec<String>,
    pub question_set_sha256: String,
}

/// 冻结选项。
///
/// 字段约定:
/// - `runs`: 被引用的运行 id（也可以是运行根目录路径），至少一个；
/// - `output`: 输出目录，缺省 `.eval/frozen`；
/// - `check`: 只核对既有文件，不写盘。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreezeOptions {
    pub runs: Vec<String>,
    pub output: Option<PathBuf>,
    pub check: bool,
}

/// 冻结结果。
///
/// 字段约定:
/// - `files`: 每个档位的产物路径与哈希，按档位字典序。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreezeReport {
    pub files: Vec<FrozenFile>,
}

/// 单个档位的冻结结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenFile {
    pub tier: String,
    pub path: PathBuf,
    pub total: usize,
    pub answerable: usize,
    pub corpus_sha256: String,
    pub question_set_sha256: String,
}

impl FreezeReport {
    /// 渲染为人读摘要（每个档位一行）。
    pub fn render(&self) -> String {
        let mut output = String::new();
        for file in &self.files {
            output.push_str(&format!(
                "{}: 可答 {}/{}，题集 {}，语料 {}，文件 {}\n",
                file.tier,
                file.answerable,
                file.total,
                file.question_set_sha256,
                file.corpus_sha256,
                file.path.display()
            ));
        }
        output
    }
}

// =========================================================
// 入口
// =========================================================

/// 重算并冻结可答题集。
///
/// 参数:
/// - `cwd`: 当前工作目录（运行根解析与默认输出目录的基准）；
/// - `options`: 冻结选项。
///
/// 返回:
/// - 成功时返回各档位文件路径与哈希；
/// - 运行产物缺失 / 无法解析、同一题 gold 判定冲突、跨运行语料身份不一致返回结构化错误；
/// - `check` 模式下既有文件缺失或内容不一致返回 `Validation`。
pub fn freeze(cwd: &Path, options: &FreezeOptions) -> RamariaResult<FreezeReport> {
    if options.runs.is_empty() {
        return Err(RamariaError::validation("freeze 至少需要一个 --run"));
    }
    let mut corpus: Option<CorpusIdentity> = None;
    let mut sample: Option<usize> = None;
    let mut tiers: BTreeMap<String, BTreeMap<String, bool>> = BTreeMap::new();

    for run_id in &options.runs {
        let root = crate::score::resolve_run_root(cwd, run_id);
        let run_sample = read_question_sample(&root)?;
        if let Some(current) = run_sample {
            match sample {
                Some(existing) if existing != current => {
                    return Err(RamariaError::validation(format!(
                        "多次运行的每档抽样题数不一致: {existing} 与 {current}"
                    )));
                }
                Some(_) => {}
                None => sample = Some(current),
            }
        }
        for line in read_items(&root)? {
            let identity = line.conditions.map(CorpusIdentity::from);
            if let Some(identity) = identity {
                match &corpus {
                    Some(existing) if *existing != identity => {
                        return Err(RamariaError::validation(format!(
                            "多次运行的语料身份不一致: {} {}（{}）与 {} {}（{}）",
                            existing.name,
                            existing.version,
                            existing.sha256,
                            identity.name,
                            identity.version,
                            identity.sha256
                        )));
                    }
                    Some(_) => {}
                    None => corpus = Some(identity),
                }
            }
            let answerable = !line.gold_message_ids.is_empty();
            let entry = tiers
                .entry(line.tier)
                .or_default()
                .entry(line.question_id.clone());
            match entry {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(answerable);
                }
                std::collections::btree_map::Entry::Occupied(existing)
                    if *existing.get() != answerable =>
                {
                    return Err(RamariaError::validation(format!(
                        "题目 {} 的可答性在不同管线 / 运行间不一致",
                        line.question_id
                    )));
                }
                std::collections::btree_map::Entry::Occupied(_) => {}
            }
        }
    }

    let corpus =
        corpus.ok_or_else(|| RamariaError::validation("运行产物缺少语料条件行，无法冻结题集"))?;
    let output_dir = options
        .output
        .clone()
        .unwrap_or_else(|| cwd.join(FROZEN_DIR));
    if !options.check {
        std::fs::create_dir_all(&output_dir).map_err(|error| {
            RamariaError::io(
                format!("创建冻结目录失败: {}", output_dir.display()),
                Some(error),
            )
        })?;
    }

    let mut files = Vec::with_capacity(tiers.len());
    for (tier, questions) in tiers {
        let total = questions.len();
        let mut question_ids: Vec<String> = questions
            .iter()
            .filter(|(_, answerable)| **answerable)
            .map(|(question_id, _)| question_id.clone())
            .collect();
        question_ids.sort();
        let question_set_sha256 = hash_question_set(&question_ids);
        let frozen = FrozenQuestions {
            artifact_kind: FROZEN_ARTIFACT_KIND.to_string(),
            schema_version: FROZEN_SCHEMA_VERSION,
            corpus: corpus.name.clone(),
            corpus_version: corpus.version.clone(),
            corpus_sha256: corpus.sha256.clone(),
            tier: tier.clone(),
            question_sample: sample,
            total,
            answerable: question_ids.len(),
            question_ids,
            question_set_sha256: question_set_sha256.clone(),
        };
        let path = output_dir.join(format!("answerable-{}.json", tier_slug(&tier)));
        if options.check {
            check_file(&path, &frozen)?;
        } else {
            write_file(&path, &frozen)?;
        }
        files.push(FrozenFile {
            tier,
            path,
            total,
            answerable: frozen.answerable,
            corpus_sha256: frozen.corpus_sha256,
            question_set_sha256,
        });
    }
    Ok(FreezeReport { files })
}

/// 题集哈希：字典序题号逐行 SHA-256。
pub fn hash_question_set(question_ids: &[String]) -> String {
    let mut hasher = Sha256::new();
    for question_id in question_ids {
        hasher.update(question_id.as_bytes());
        hasher.update(b"\n");
    }
    format!("{:x}", hasher.finalize())
}

// =========================================================
// 读取
// =========================================================

/// 逐题产物中冻结所需的最小字段。
#[derive(Debug, Deserialize)]
struct FrozenLine {
    question_id: String,
    tier: String,
    #[serde(default)]
    gold_message_ids: Vec<String>,
    #[serde(default)]
    conditions: Option<CorpusLine>,
}

/// 逐题产物中重复写入的语料身份。
#[derive(Debug, Deserialize)]
struct CorpusLine {
    corpus_name: String,
    corpus_version: String,
    corpus_sha256: String,
}

/// 语料身份（跨运行比较用）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct CorpusIdentity {
    name: String,
    version: String,
    sha256: String,
}

impl From<CorpusLine> for CorpusIdentity {
    fn from(line: CorpusLine) -> Self {
        Self {
            name: line.corpus_name,
            version: line.corpus_version,
            sha256: line.corpus_sha256,
        }
    }
}

/// 读取一次运行的逐题产物。
fn read_items(root: &Path) -> RamariaResult<Vec<FrozenLine>> {
    let path = root.join(ITEMS_FILE);
    let text = std::fs::read_to_string(&path).map_err(|error| {
        RamariaError::io(
            format!("读取逐题产物失败: {}（请确认运行 id）", path.display()),
            Some(error),
        )
    })?;
    let mut lines = Vec::new();
    for (number, raw) in text.lines().enumerate() {
        if raw.trim().is_empty() {
            continue;
        }
        let line: FrozenLine = serde_json::from_str(raw).map_err(|error| {
            RamariaError::validation(format!(
                "解析逐题产物失败: {} 第 {} 行: {error}",
                path.display(),
                number + 1
            ))
        })?;
        lines.push(line);
    }
    Ok(lines)
}

/// 读取运行状态中的每档抽样题数（缺失或不可解析时为 `None`）。
fn read_question_sample(root: &Path) -> RamariaResult<Option<usize>> {
    #[derive(Deserialize)]
    struct RunDoc {
        matrix: RunMatrix,
    }

    let path = root.join(super::workspace::RUN_FILE);
    let text = std::fs::read_to_string(&path).map_err(|error| {
        RamariaError::io(
            format!("读取运行状态失败: {}（请确认运行 id）", path.display()),
            Some(error),
        )
    })?;
    let doc: RunDoc = serde_json::from_str(&text).map_err(|error| {
        RamariaError::validation(format!("解析运行状态失败: {}: {error}", path.display()))
    })?;
    Ok(doc.matrix.run.question_sample)
}

// =========================================================
// 写出与核对
// =========================================================

/// 序列化为稳定 JSON（两空格缩进 + 结尾换行）。
fn serialize(frozen: &FrozenQuestions) -> RamariaResult<String> {
    let text =
        serde_json::to_string_pretty(frozen).map_err(|error| RamariaError::Serialization {
            context: format!("序列化冻结题集失败: {}", frozen.tier),
            source: Some(Box::new(error)),
            trace_id: None,
        })?;
    Ok(format!("{text}\n"))
}

/// 写入单个档位的冻结文件。
fn write_file(path: &Path, frozen: &FrozenQuestions) -> RamariaResult<()> {
    let text = serialize(frozen)?;
    std::fs::write(path, text).map_err(|error| {
        RamariaError::io(format!("写入冻结题集失败: {}", path.display()), Some(error))
    })
}

/// 核对既有冻结文件与重算结果一致。
fn check_file(path: &Path, expected: &FrozenQuestions) -> RamariaResult<()> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        RamariaError::io(
            format!(
                "读取冻结题集失败: {}（首次请去掉 --check 生成）",
                path.display()
            ),
            Some(error),
        )
    })?;
    let actual: FrozenQuestions = serde_json::from_str(&text).map_err(|error| {
        RamariaError::validation(format!("解析冻结题集失败: {}: {error}", path.display()))
    })?;
    if actual != *expected {
        return Err(RamariaError::validation(format!(
            "冻结题集与重算结果不一致: {}（记录题集 {}，重算题集 {}）",
            path.display(),
            actual.question_set_sha256,
            expected.question_set_sha256
        )));
    }
    Ok(())
}
