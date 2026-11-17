//! crates/ramaria-eval/src/score/persona/reference.rs - Ramaria 评测语气维人格基线
//!
//! 设计特点:
//! - 逐 persona 从工作库读三份来源：风格统计、对话示例与 active 画像，任一失败只告警跳过
//! - 对话示例优先取已选条目；没有已选时从候选池按效价降序、长度升序取前 3 条
//! - 渲染是纯函数：风格规则 / 对话示例 / 画像三段固定顺序，各段自带上限
//! - 风格规则缺失时退回统计摘要（样本量、句长均值与高频口癖词），只读 stats_json
//! - 参考文本最终截到 1200 字符，避免长基线挤占判分提示
//! - 三段全空的 persona 不放 map：该人格的题语气维不计分

use std::collections::{BTreeMap, BTreeSet};

use ramaria_core::text::truncate_chars_bare;
use ramaria_core::traits::StorageBackend;
use ramaria_core::types::{PersonaExample, PersonaStyleStats, PersonalityTrait, TraitStatus};
use serde_json::Value;

/// 语气维参考的口径标识：参考取人格基线，不取参考答案。
pub(crate) const TONE_REFERENCE_PERSONA: &str = "persona_baseline";

/// 参考文本的字符上限。
const REFERENCE_MAX_CHARS: usize = 1200;

/// 对话示例条数上限。
const EXAMPLE_LIMIT: usize = 3;

/// 对话示例中「对方」单条字符上限。
const EXAMPLE_PARTNER_CHARS: usize = 40;

/// 对话示例中「你」单条字符上限。
const EXAMPLE_REPLY_CHARS: usize = 80;

/// 画像条数上限。
const TRAIT_LIMIT: usize = 5;

/// 画像单字段字符上限。
const TRAIT_FIELD_CHARS: usize = 50;

/// 统计摘要取用的口癖词个数。
const WORD_FREQ_LIMIT: usize = 3;

// =========================================================
// 取样
// =========================================================

/// 逐 persona 组装语气维参考文本。
///
/// 参数:
/// - `storage`: 条件工作库的存储后端（读风格统计、已选示例与画像）；
/// - `personas`: 该工作库下参与判分的 persona 集合。
///
/// 返回:
/// - persona → 参考文本，只含渲染出内容的条目；
/// - 任一来源读取失败只记 warn 并按空处理，不让判分失败。
pub(crate) async fn build_tone_references(
    storage: &dyn StorageBackend,
    personas: &BTreeSet<String>,
) -> BTreeMap<String, String> {
    let mut references = BTreeMap::new();
    for persona in personas {
        let style = match storage.get_style_stats(persona).await {
            Ok(style) => style,
            Err(error) => {
                tracing::warn!(
                    persona = %persona,
                    error = %error,
                    "读取风格统计失败，语气基线缺该来源"
                );
                None
            }
        };
        let mut examples = match storage.list_selected_examples(persona).await {
            Ok(examples) if !examples.is_empty() => examples,
            Ok(_) => storage
                .list_all_examples(persona)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(
                        persona = %persona,
                        error = %error,
                        "读取候选对话示例失败，语气基线缺该来源"
                    );
                    Vec::new()
                }),
            Err(error) => {
                tracing::warn!(
                    persona = %persona,
                    error = %error,
                    "读取对话示例失败，语气基线缺该来源"
                );
                Vec::new()
            }
        };
        // 候选池按效价降序、长度升序取前几条：优先积极且简短的日常回复。
        examples.sort_by(|left, right| {
            right
                .valence
                .total_cmp(&left.valence)
                .then_with(|| left.length.cmp(&right.length))
        });
        let traits = match storage.list_traits_by_persona(persona).await {
            Ok(traits) => traits,
            Err(error) => {
                tracing::warn!(
                    persona = %persona,
                    error = %error,
                    "读取画像失败，语气基线缺该来源"
                );
                Vec::new()
            }
        };
        if let Some(text) = render_reference(style.as_ref(), &examples, &traits) {
            references.insert(persona.clone(), text);
        }
    }
    references
}

// =========================================================
// 渲染
// =========================================================

/// 把三份来源渲染成一段参考文本。
///
/// 参数:
/// - `style`: 风格统计；`rule_text` 非空时直接用，否则解析 `stats_json` 出统计摘要；
/// - `examples`: 已选对话示例，最多取 3 条；
/// - `traits`: 人格画像，只取 active，最多取 5 条。
///
/// 返回:
/// - 三段皆空时返回 `None`；
/// - 否则按风格规则 / 对话示例 / 画像的顺序换行拼接，并截到 1200 字符。
pub(crate) fn render_reference(
    style: Option<&PersonaStyleStats>,
    examples: &[PersonaExample],
    traits: &[PersonalityTrait],
) -> Option<String> {
    let mut sections = Vec::new();
    if let Some(section) = style_section(style) {
        sections.push(section);
    }
    if let Some(section) = examples_section(examples) {
        sections.push(section);
    }
    if let Some(section) = traits_section(traits) {
        sections.push(section);
    }
    if sections.is_empty() {
        return None;
    }
    Some(truncate_chars_bare(
        &sections.join("\n"),
        REFERENCE_MAX_CHARS,
    ))
}

/// 风格规则段：优先用规则文本，缺失时退回统计摘要。
fn style_section(style: Option<&PersonaStyleStats>) -> Option<String> {
    let style = style?;
    let rule = style.rule_text.as_deref().unwrap_or("").trim();
    if !rule.is_empty() {
        return Some(format!("【风格规则】{rule}"));
    }
    style_summary(&style.stats_json).map(|summary| format!("【风格规则】{summary}"))
}

/// 由 `stats_json` 拼一行统计摘要；三项都取不到时返回 `None`。
///
/// 说明: 只读结构化统计（样本量 / 句长均值 / 口癖词），不引用任何原文。
fn style_summary(stats_json: &str) -> Option<String> {
    let value: Value = serde_json::from_str(stats_json).ok()?;
    let mut parts = Vec::new();
    if let Some(count) = value.get("sample_count").and_then(Value::as_u64) {
        parts.push(format!("样本 {count} 条"));
    }
    if let Some(mean) = value.get("sentence_len_mean").and_then(Value::as_f64) {
        parts.push(format!("句长均值 {mean}"));
    }
    let words: Vec<String> = value
        .get("word_freq")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.as_array()?.first()?.as_str())
                .take(WORD_FREQ_LIMIT)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if !words.is_empty() {
        parts.push(format!("口癖 {}", words.join("、")));
    }
    (!parts.is_empty()).then(|| parts.join("；"))
}

/// 对话示例段：每条一行 `对方：… / 你：…`。
fn examples_section(examples: &[PersonaExample]) -> Option<String> {
    let lines: Vec<String> = examples
        .iter()
        .filter(|example| !example.partner.trim().is_empty() || !example.reply.trim().is_empty())
        .take(EXAMPLE_LIMIT)
        .map(|example| {
            format!(
                "对方：{} / 你：{}",
                truncate_chars_bare(example.partner.trim(), EXAMPLE_PARTNER_CHARS),
                truncate_chars_bare(example.reply.trim(), EXAMPLE_REPLY_CHARS)
            )
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    Some(format!("【对话示例】\n{}", lines.join("\n")))
}

/// 画像段：只取 active 画像，每条一行 `标签：含义`。
fn traits_section(traits: &[PersonalityTrait]) -> Option<String> {
    let lines: Vec<String> = traits
        .iter()
        .filter(|trait_item| trait_item.status == TraitStatus::Active)
        .filter(|trait_item| {
            !trait_item.trait_label.trim().is_empty() || !trait_item.meaning.trim().is_empty()
        })
        .take(TRAIT_LIMIT)
        .map(|trait_item| {
            format!(
                "{}：{}",
                truncate_chars_bare(trait_item.trait_label.trim(), TRAIT_FIELD_CHARS),
                truncate_chars_bare(trait_item.meaning.trim(), TRAIT_FIELD_CHARS)
            )
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    Some(format!("【画像】\n{}", lines.join("\n")))
}
