//! crates/ramaria-memory/src/event/prompt/tests.rs - 事件抽取提示词单元测试
//!
//! 设计特点:
//! - 位于 event::prompt 模块内，经 use super::* 取用被测项（含私有项）。
//! - 由父文件以 #[cfg(test)] mod tests; 收纳，与生产代码物理隔离。
//! - 用例为确定性断言，可离线运行。

use super::*;

/// 阶段 2 用例的候选块（与 pipeline 的格式化结构一致）。
const CANDIDATE_BLOCK: &str = "[候选 1] 标题：事件\n摘要：描述\n来源 L1：[1]";

/// 构建单候选的阶段 2 Prompt。
fn expansion_prompt(l1_text: &str) -> String {
    build_event_extraction_prompt(CANDIDATE_BLOCK, 1, l1_text)
}

// =========================================================
// 阶段 1：候选枚举 Prompt
// =========================================================

/// 候选 Prompt 必须包含召回语义：不设上限、不得因置信度低 / 信息少 / 不确定省略。
#[test]
fn candidate_prompt_states_recall_rules() {
    let prompt = build_event_candidate_prompt("[1] 2025-01-01 测试摘要");
    assert!(prompt.contains("不设上限"), "应说明候选数量不设上限");
    assert!(prompt.contains("置信度低"), "应禁止按置信度省略候选");
    assert!(prompt.contains("信息少"), "应禁止按信息量省略候选");
    assert!(prompt.contains("不确定"), "应禁止按不确定性省略候选");
    assert!(prompt.contains("空数组"), "应说明唯一允许的空结果条件");
    assert!(prompt.contains("重要性从高到低"), "应按重要性排序");
}

/// 候选 Prompt 不得出现任何具体数量上限（含数字 5 与 max_events 字样）。
#[test]
fn candidate_prompt_has_no_numeric_cap() {
    assert!(
        !EVENT_CANDIDATE_PROMPT.contains('5'),
        "候选模板不应出现数字 5（数量上限只属于代码截断与展开阶段）"
    );
    let prompt = build_event_candidate_prompt("测试摘要");
    assert!(
        !prompt.contains("max_events"),
        "候选 Prompt 不应出现 max_events"
    );
    assert!(!prompt.contains("最多提取"), "候选 Prompt 不应写死提取条数");
}

/// 候选 Prompt 字段与 JSON 形态：title / summary / source_l1_indexes / confidence。
#[test]
fn candidate_prompt_declares_candidate_schema() {
    let prompt = build_event_candidate_prompt("[1] 2025-01-01 测试摘要");
    assert!(prompt.contains("candidates"));
    assert!(prompt.contains("title"));
    assert!(prompt.contains("summary"));
    assert!(prompt.contains("source_l1_indexes"));
    assert!(prompt.contains("confidence"));
    assert!(prompt.contains("从 1 开始"), "来源序号应为 1-based");
    assert!(!prompt.contains("relations"), "阶段 1 不做关系提取");
    assert!(!prompt.contains("motives"), "阶段 1 不做 11 字段展开");
}

/// 候选 Prompt 保留角色区分规则。
#[test]
fn candidate_prompt_keeps_role_distinction() {
    let prompt = build_event_candidate_prompt("[1] 2025-01-01 测试摘要");
    assert!(prompt.contains("角色区分"));
    assert!(prompt.contains("另一方"));
    assert!(prompt.contains("不得互换"));
}

/// 候选 Prompt 注入 L1 文本与 persona 名称。
#[test]
fn candidate_prompt_injects_l1_and_persona() {
    let l1_text = "[1] 2025-06-01 张三去看了电影";
    let prompt = build_event_candidate_prompt_for_persona(l1_text, "张三", Some("李四"));
    assert!(prompt.contains(l1_text));
    assert!(prompt.contains("张三"));
    assert!(prompt.contains("对话方：李四"), "应注入对话另一方提示");
    assert!(!prompt.contains("用户"), "persona 版应替换掉'用户'");
}

// =========================================================
// 阶段 2：字段展开 Prompt
// =========================================================

#[test]
fn event_prompt_contains_required_fields() {
    let prompt = expansion_prompt("[1] 2025-01-01 测试摘要");
    assert!(prompt.contains("title"));
    assert!(prompt.contains("summary"));
    assert!(prompt.contains("confidence"));
    assert!(prompt.contains("salience"));
    assert!(prompt.contains("valence"));
    assert!(prompt.contains("presentation"));
    assert!(prompt.contains("share"));
    assert!(prompt.contains("attitude"));
    assert!(prompt.contains("participants"));
    assert!(prompt.contains("keywords"));
}

#[test]
fn event_prompt_contains_motives_field() {
    let prompt = expansion_prompt("[1] 2025-01-01 测试摘要");
    assert!(prompt.contains("motives"), "prompt 应包含 motives 字段");
    assert!(prompt.contains("自我保护"));
    assert!(prompt.contains("归属"));
    assert!(prompt.contains("求知"));
}

#[test]
fn event_prompt_contains_relations_format() {
    let prompt = expansion_prompt("[1] 2025-01-01 测试摘要");
    assert!(prompt.contains("relations"), "prompt 应包含 relations 数组");
    assert!(prompt.contains("from_index"));
    assert!(prompt.contains("to_index"));
    assert!(prompt.contains("CausedBy"));
    assert!(prompt.contains("PartOf"));
    assert!(prompt.contains("RelatedTo"));
    assert!(prompt.contains("ContinuedBy"));
    assert!(prompt.contains("Contradicts"));
    assert!(prompt.contains("Timeline"));
}

#[test]
fn event_prompt_contains_role_distinction_rules() {
    let prompt = expansion_prompt("[1] 2025-01-01 测试摘要");
    assert!(
        prompt.contains("角色区分"),
        "v2.0: prompt 应包含角色区分段落"
    );
    assert!(prompt.contains("另一方"));
    assert!(prompt.contains("用户主动"));
    assert!(prompt.contains("逻辑错误"));
}

/// 展开 Prompt 注入候选块与数量约束（逐条展开、不得增删）。
#[test]
fn expansion_prompt_injects_candidate_block_and_count() {
    let prompt = build_event_extraction_prompt(CANDIDATE_BLOCK, 3, "[1] 2025-01-01 测试摘要");
    assert!(prompt.contains(CANDIDATE_BLOCK), "应注入候选块");
    assert!(prompt.contains("共 3 条"), "应写入候选条数");
    assert!(prompt.contains("不得增删"), "应禁止增删候选");
    assert!(prompt.contains("不得改变顺序"), "应要求顺序一致");
    assert!(!prompt.contains("{candidate_block}"), "占位符应全部替换");
    assert!(!prompt.contains("{candidate_count}"), "占位符应全部替换");
}

/// v1.4 M4：提取 Prompt 含因果线索段落——
/// cause 槽位说明、仅供背景参考标注、防编造约束。
#[test]
fn event_prompt_contains_evidence_clue_section() {
    let prompt = expansion_prompt("[1] 2025-01-01 测试摘要");
    assert!(prompt.contains("因果线索"), "应包含因果线索规则段落");
    assert!(prompt.contains("[线索]"), "应说明 [线索] 行格式");
    assert!(prompt.contains("cause"), "应说明 cause 槽位");
    assert!(prompt.contains("仅供背景参考"), "应标注仅供背景参考");
    assert!(
        prompt.contains("CausedBy"),
        "cause 应与 CausedBy 关系提取关联"
    );
    assert!(prompt.contains("不得"), "应禁止依据线索编造新事件");
}

/// v1.4 M4：因果线索段落同时存在于 persona 替换版本（导入场景）。
#[test]
fn persona_prompt_keeps_evidence_clue_section() {
    let prompt = build_event_extraction_prompt_for_persona(
        CANDIDATE_BLOCK,
        1,
        "[1] 2025-01-01 测试",
        "张三",
        None,
    );
    assert!(
        prompt.contains("因果线索"),
        "persona 版 prompt 也应含因果线索段落"
    );
    assert!(prompt.contains("cause"));
}

#[test]
fn persona_prompt_injects_other_party_hint() {
    let prompt = build_event_extraction_prompt_for_persona(
        CANDIDATE_BLOCK,
        1,
        "[1] 2025-01-01 测试",
        "张三",
        Some("李四"),
    );
    assert!(prompt.contains("张三"), "应包含 persona 名称");
    assert!(prompt.contains("李四"), "应包含对话另一方名称");
    assert!(prompt.contains("对话方：李四"));
}

#[test]
fn persona_prompt_no_other_party_no_hint() {
    let prompt = build_event_extraction_prompt_for_persona(
        CANDIDATE_BLOCK,
        1,
        "[1] 2025-01-01 测试",
        "张三",
        None,
    );
    assert!(prompt.contains("张三"));
    assert!(!prompt.contains("对话方"), "无另一方时不应注入角色提示");
}

#[test]
fn event_prompt_injects_l1_text() {
    let l1_text = "[1] 2025-06-01 用户去看了电影";
    let prompt = expansion_prompt(l1_text);
    assert!(prompt.contains(l1_text));
}

#[test]
fn event_prompt_contains_valence_options() {
    let prompt = expansion_prompt("test");
    for val in &["-1.0", "-0.5", "0.0", "0.5", "1.0"] {
        assert!(prompt.contains(val), "prompt should mention {val}");
    }
}

#[test]
fn event_prompt_contains_presentation_options() {
    let prompt = expansion_prompt("test");
    assert!(prompt.contains("objective"));
    assert!(prompt.contains("subjective"));
    assert!(prompt.contains("mixed"));
}

#[test]
fn paraphrase_prompt_injects_both_fields() {
    let attitude = "被批评后很沮丧";
    let context = "用户在工作汇报后被领导批评了PPT做得不好";
    let prompt = build_paraphrase_prompt(attitude, context);
    assert!(prompt.contains(attitude));
    assert!(prompt.contains(context));
}

#[test]
fn paraphrase_prompt_has_instructions() {
    let prompt = build_paraphrase_prompt("test", "context");
    assert!(prompt.contains("去情境化"));
    assert!(prompt.contains("第三人称"));
    assert!(prompt.contains("不超过 30 字"));
}

// =========================================================
// build_event_extraction_prompt_with_context 测试
// =========================================================

use crate::event::context_retriever::ContextDocument;

#[test]
fn prompt_with_context_injects_context_section() {
    let context_docs = vec![ContextDocument {
        summary: "历史事件1: 完成Rust项目".to_string(),
        layer: "l2".to_string(),
        source_channel: "exact".to_string(),
        score: 1.0,
    }];
    let prompt = build_event_extraction_prompt_with_context(
        CANDIDATE_BLOCK,
        1,
        "[1] 2025-01-01 测试摘要",
        &context_docs,
    );
    assert!(prompt.contains("仅供参考"));
    assert!(prompt.contains("不得据此编造"));
    assert!(prompt.contains("[L2] 历史事件1"));
}

#[test]
fn prompt_with_context_empty_docs_no_injection() {
    let prompt = build_event_extraction_prompt_with_context(
        CANDIDATE_BLOCK,
        1,
        "[1] 2025-01-01 测试摘要",
        &[],
    );
    // 空上下文 → 不注入补充背景段落（基础模板自带
    // "因果线索（仅供背景参考）"段落，因此断言补充背景专属标题）
    assert!(
        !prompt.contains("### 补充背景"),
        "空上下文不应注入补充背景段落"
    );
    assert!(
        !prompt.contains("[L1]") && !prompt.contains("[L2]"),
        "不应有上下文条目"
    );
    assert!(prompt.contains("测试摘要"));
}

#[test]
fn prompt_with_context_multiple_docs() {
    let context_docs = vec![
        ContextDocument {
            summary: "历史L1: Rust编程".to_string(),
            layer: "l1".to_string(),
            source_channel: "exact".to_string(),
            score: 1.0,
        },
        ContextDocument {
            summary: "历史L2: 完成Rust项目".to_string(),
            layer: "l2".to_string(),
            source_channel: "substring".to_string(),
            score: 0.5,
        },
    ];
    let prompt = build_event_extraction_prompt_with_context(
        CANDIDATE_BLOCK,
        1,
        "[1] 2025-01-01 测试摘要",
        &context_docs,
    );
    assert!(prompt.contains("[L1] 历史L1: Rust编程"));
    assert!(prompt.contains("[L2] 历史L2: 完成Rust项目"));
}

#[test]
fn prompt_with_context_contains_merge_instruction() {
    let context_docs = vec![ContextDocument {
        summary: "历史事件".to_string(),
        layer: "l2".to_string(),
        source_channel: "exact".to_string(),
        score: 1.0,
    }];
    let prompt = build_event_extraction_prompt_with_context(
        CANDIDATE_BLOCK,
        1,
        "[1] 2025-01-01 测试摘要",
        &context_docs,
    );
    // 验证去重约束已注入
    assert!(prompt.contains("合并"));
    assert!(prompt.contains("而非新建事件"));
    assert!(prompt.contains("直接复制为新事件"));
}

/// 示例与约束一致性：示例中的 `salience` 取五档值、
/// `share` 避开被约束点名的 0.3 / 0.7 锚点——示例矛盾会直接污染输出分布。
#[test]
fn event_prompt_example_matches_constraints() {
    let prompt = expansion_prompt("[1] 2025-01-01 测试摘要");
    assert!(
        prompt.contains(r#""salience":0.75"#),
        "示例 salience 应取五档值 0.75"
    );
    assert!(
        !prompt.contains(r#""salience":0.7,"#),
        "不应残留非五档示例值"
    );
    assert!(
        prompt.contains(r#""share":0.45"#),
        "示例 share 应取连续值并避开 0.3 / 0.7 锚点"
    );
}
