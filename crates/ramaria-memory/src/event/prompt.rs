//! crates/ramaria-memory/src/event/prompt.rs - 事件提取 Prompt 模板
//!
//! 设计特点:
//! - 两阶段契约: 候选枚举（召回）与字段展开（质量与关系）各自独立模板
//! - 候选枚举不设数量上限、不做字段展开，按重要性排序并保留角色区分
//! - 展开模板复用同一份 11 字段 schema，按候选条数逐条展开、不得增删
//! - 支持注入补充上下文段落（CompositeIndex 检索结果），标注防编造约束
//! - Paraphrase Prompt: 将态度的自然语言去情境化重述
//! - 严格 JSON 输出格式约束，引导 LLM 生成合规事件

// =========================================================
// 事件候选枚举 Prompt（阶段 1：召回）
// =========================================================

/// 事件候选枚举 Prompt 模板。
///
/// 用途:
/// - 从同一分析对象的多条未吸收 L1 摘要中枚举所有可成为事件的内容；
/// - 只输出候选骨架（title / summary / 来源序号 / confidence），不展开字段。
///
/// 关键约束:
/// - 候选数量不设上限，不得因置信度低、信息少或不确定而省略；
/// - 不合并无关内容，只有同一件事分散在多条 L1 时才合并；
/// - 只有整批 L1 在事实与行为上完全空白时才返回空数组。
///
/// 输出: `{"candidates":[{"title":"...","summary":"...","source_l1_indexes":[1,2],"confidence":0.8}]}`
pub const EVENT_CANDIDATE_PROMPT: &str = r#"# Context（背景）
你是一个事件候选枚举助手。下面给出同一个人的多条对话摘要（L1）。你的任务是把其中所有可以成为独立事件的内容枚举出来，不展开字段。

# Role（角色定位）
你以严谨的历史学家的视角审视对话摘要：每条候选必须能在摘要正文中找到依据，不得凭空编造。你同时具备心理学视角，能识别行为背后的动机线索。

# Action（执行任务）

## 枚举规则
- 列出所有可以成为事件的内容：一次明确的行动、一段经历、一个决定、一次互动、一次情绪或态度的明确表达、一段状态的变化，都应成为候选。
- 候选数量不设上限：本批摘要有多少值得记录的内容就列出多少条候选，不得因为置信度低、信息少或不确定而省略。
- 不合并无关内容：不同主题、不同人物、不同时间的内容各自独立成条；只有同一件事分散在多条 L1 中时，才合并为一条候选。
- 按重要性从高到低排列：越能反映此人经历与状态的内容越靠前。
- 保留角色区分：分清分析对象（"用户"）与对话另一方，行为归属不得互换。
- 只有整批 L1 在事实与行为上完全空白、没有任何可记录内容时，才返回空数组。

## 候选字段
| 字段 | 类型 | 约束 |
|------|------|------|
| `title` | string | ≤20 字中文标题，概括该候选 |
| `summary` | string | 1–2 句话，用"用户"指代分析对象 |
| `source_l1_indexes` | [int] | 支撑该候选的 L1 序号，序号取自下方列表的 `[n]`（从 1 开始），可多个 |
| `confidence` | float | 0.0–1.0，该候选的事实确凿度；推测内容也可列出，用较低值表示 |

本阶段不做字段展开，也不提取事件关系。

# Format（输出格式）
你的整个回复必须是一个裸 JSON 对象，以 { 开头、以 } 结尾，不要添加任何其他内容：

{"candidates":[{"title":"...","summary":"...","source_l1_indexes":[1,2],"confidence":0.8}]}

# Target（质量目标）
- 候选覆盖本批 L1 的全部可记录内容，不因不确定而漏项
- 每条候选的 summary 独立可理解
- 来源序号必须是下方列表中真实存在的序号

---

# 待分析的 L1 摘要
{l1_summaries}"#;

// =========================================================
// 事件字段展开 Prompt（阶段 2：质量与关系）
// =========================================================

/// 事件字段展开 Prompt 模板。
///
/// CRAFT 框架:
/// - Context: 明确任务背景——把已选候选逐条展开为完整事件。
/// - Role: 历史学家视角（证据驱动）+ 心理学视角（动机推断）。
/// - Action: 两个子任务——逐条展开（11 字段）+ 关系提取（6 种类型）。
/// - Format: 严格 JSON 输出（裸 JSON，不加 markdown 代码块）。
/// - Target: 质量目标（独立可理解、宁缺毋滥、动机不凭空猜测）。
///
/// 占位符:
/// - `{candidate_count}`: 待展开的候选条数。
/// - `{candidate_block}`: 格式化后的候选块（标题 / 摘要 / 来源序号）。
/// - `{l1_summaries}`: 本簇格式化后的 L1 摘要列表。
///
/// 关键约束:
/// - 每条候选必须展开为一条事件，不得增删、不得合并、顺序一致
/// - confidence < 0.6 的事件不参与后续性格推断
/// - share 不设推断阈值，仅在 RAG 暴露环节过滤（share >= 0.3）
pub const EVENT_EXTRACTION_PROMPT: &str = r#"# Context（背景）
你是一个事件展开助手。下方已经给出从多条对话摘要（L1）中枚举出的候选事件，共 {candidate_count} 条。请把每条候选展开为字段完整的事件，并推断事件之间的因果关系。

# Role（角色定位）
你以严谨的历史学家的视角审视对话摘要：每条事件必须有摘要中的具体内容支撑，不可凭空编造。你同时具备心理学视角，能从对话中推断行为背后的底层动机。

# Action（执行任务）

## 待展开的候选事件（共 {candidate_count} 条）
{candidate_block}

## 子任务 1：候选展开
把每条候选展开为一条事件，每条事件包含以下字段：

| 字段 | 类型 | 约束 |
|------|------|------|
| `title` | string | ≤20 字中文标题，概括事件核心 |
| `summary` | string | 2–3 句话，从分析对象的视角描述，用"用户"指代此人 |
| `keywords` | string | 5–8 个中文名词，逗号分隔（含分类标签+地点，禁止英文关键词） |
| `participants` | [string] | 除"用户"外的参与者名称或角色，无则空数组 `[]` |
| `confidence` | float | 0.0–1.0，事实确凿度。确凿=1.0（"用户明确说了..."），推测≈0.5（"可能发生了..."）。<0.6 不参与后续性格推断但事件仍可输出 |
| `salience` | float | 五档离散：0.0 / 0.25 / 0.5 / 0.75 / 1.0（定义同 L1） |
| `valence` | float | 五档离散：-1.0 / -0.5 / 0.0 / 0.5 / 1.0（定义同 L1） |
| `presentation` | string | 三选一："objective"（客观事实）/ "subjective"（主观感受）/ "mixed"（混合） |
| `share` | float | 0.0–1.0，该事件内容是否适合告诉他人。鼓励使用连续值（如 0.45, 0.55, 0.85），避免仅使用 0.3 和 0.7 两个锚点 |
| `attitude` | string | 对此事的态度（自然语言一句话）。即使是碎片化闲聊，也从语气和措辞中推断基本态度倾向（如"平和陈述""略带抱怨""敷衍回应""轻松调侃"）。确无任何态度线索时填"中性交流"，不填空字符串 |
| `motives` | [string] | 底层动机，从以下七类中选择最相关的 1–3 个：自我保护 / 归属 / 地位 / 自主 / 公平 / 养育 / 求知。无法判断时空数组 `[]` |

展开规则:
- 候选共 {candidate_count} 条：必须逐条展开，输出 events 的第 i 条对应候选的第 i 条，不得增删、不得合并、不得改变顺序。
- 候选的 title 与 summary 是事件骨架，展开时保留其语义；可用下方 L1 摘要补全细节，但不得编造 L1 中不存在的事实。

## 子任务 2：事件关系提取
提取事件间的因果关系，每条关系包含：
- `from_index` / `to_index`：引用 events 数组中的索引（从 0 开始），表示 from → to 的方向
- `kind`：六选一——
  - `"CausedBy"` — from 是 to 的因果前因
  - `"PartOf"` — from 是 to 的子事件
  - `"RelatedTo"` — 一般主题关联
  - `"ContinuedBy"` — from 被 to 延续/发展
  - `"Contradicts"` — from 与 to 矛盾
  - `"Timeline"` — 纯时序先后（无因果关系时使用）
- `weight`：0.0–1.0，关系确信度
- `detail`：1 句话简述关系逻辑
- 无明显关系时空数组 `[]`

## 关键规则

### 角色区分（极其重要——违反此规则将导致性格推断错误）
- 对话可能涉及两方。L1 摘要中嵌入的对话内容如果包含发送者标识（如"[昵称] 消息内容"），请仔细区分谁是"用户"（分析对象）、谁是另一方。
- 互动归属：用户主动 → "用户主动..."；对方发起 → "对方...，用户回应..."
- 参与者列表中包含另一方（如适用）。
- **严禁**出现"用户向用户发送了..."或"用户向自己..."等逻辑错误。

### 展开边界
- 只展开候选列表中的事件：候选之外的 L1 内容仅用于补全已选候选，不得新增事件。
- 同一候选分散在多条 L1 中时，在一条事件内合并描述，不要拆成多条。

### 因果线索（evidence_notes，仅供背景参考）
- 每条 L1 摘要可能附带 `[线索]` 行，含可选槽位：`time`（时间点）、`who`（人物）、`cause`（原因/触发条件）
- `cause` 槽位是摘要阶段记录的短句因果线索，仅用于帮助判断关系提取中 `CausedBy` 的方向与置信度，**不视为独立事实断言**
- 线索内容如未在 L1 摘要正文中出现，**不得**据此编造新事件；事件本身必须基于摘要正文

# Format（输出格式）
你的整个回复必须是一个裸 JSON 对象，以 { 开头、以 } 结尾，不要添加任何其他内容：

{"events":[{"title":"...","summary":"...","keywords":"...","participants":[],"confidence":0.8,"salience":0.75,"valence":-0.5,"presentation":"subjective","share":0.45,"attitude":"...","motives":["..."]}],"relations":[{"from_index":0,"to_index":1,"kind":"CausedBy","weight":0.8,"detail":"..."}]}

# Target（质量目标）
- 每条事件的 summary 独立可理解（脱离 L1 原文仍有信息量）
- 关系提取宁缺毋滥——无明显关系时空数组比强行编造好
- 动机推断基于对话中的隐含线索（语气、措辞、上下文），不凭空猜测
- attitude 不要填空字符串，至少填"中性交流"

---

# 待分析的 L1 摘要
{l1_summaries}"#;

// =========================================================
// 补充上下文段落模板
// =========================================================

/// 补充上下文段落的标题/说明。
///
/// 注入到字段展开 Prompt 中，标注以下约束:
/// - "仅供背景参考": 明确告知 LLM 不得将历史事件直接复制为当前事件。
/// - "不得据此编造新事件": 防止 LLM 基于未在当前 L1 中出现的上下文虚构事件。
/// - "事件重合时优先合并": 若当前 L1 与历史事件高度相似，应提高 confidence 而非新建重复事件。
pub const CONTEXT_SECTION_HEADER: &str = "\
### 补充背景（仅供参考——不得据此编造新事件）
以下是与当前对话主题相关的历史记忆。这些是**补充信息**，只能用于：
1. 若当前 L1 中的内容与以下历史事件高度重合（相同人物、相同主题、相近时间），
   应**合并**为同一事件并提高 confidence，而非新建事件。
2. **严禁**将以下历史事件直接复制为新事件——每条事件必须基于当前 L1 摘要。
3. 以下信息中的人物和事件如未在当前 L1 中出现，**不得**据此编造新事件：";

/// 单条上下文文档的格式化模板。
///
/// 格式: `- [层级] 文档摘要`
pub const CONTEXT_ITEM_TEMPLATE: &str = "- [{layer}] {summary}";

// =========================================================
// Paraphrase Prompt
// =========================================================

/// 态度去情境化重述 Prompt。
///
/// CRAFT 框架:
/// - Context: 明确任务背景——态度→通用行为模式。
/// - Role: 个案抽象为模式的心理学研究者视角。
/// - Action: 去情境化重述（剥离实体、保留情感核心）。
/// - Format: 纯文本 ≤30 字，第三人称。
/// - Target: 质量目标+示例。
///
/// 用途: 将态度的自然语言原文（如"被老板批评后很沮丧"）剥离具体实体，
/// 转为通用模式描述（如"面对权威批评时倾向于沮丧"）。
///
/// 结果: 缓存到 `memory_events.paraphrase` 列，避免每次 System Prompt 构建时重调 LLM。
pub const PARAPHRASE_PROMPT: &str = r#"# Context（背景）
你是一个心理分析助手。将具体的态度描述转化为去情境化的通用行为模式表述——剥离具体实体（人名、地名、时间），保留情感核心和反应模式的本质。

# Role（角色定位）
你像一个将个案抽象为模式的心理学研究者：只关心"这个人在什么类型的情境下会产生什么类型的情感反应"，不关心具体是谁、在哪、什么时候。

# Action（执行任务）
将下方的态度原文进行去情境化重述。

# Format（输出格式）
- 第三人称（"此人倾向于..."或"面对...时，会..."）
- 不超过 30 字
- **纯文本，不要 JSON，不要引号，不要 markdown**
- 保留情感色彩和反应模式的核心特征
- 不引入原文中没有的新信息

# Target（质量目标）
- 原文"被老板批评后很沮丧" → "面对权威批评时倾向于沮丧"
- 原文"和朋友出去玩很开心" → "在社交活动中容易获得愉悦感"
- 原文"对项目成功感到自豪" → "在成就被认可时产生强烈自豪感"
- 如果原文已经是通用描述，可以微调但不要过度改写以致丢失原意

---

# 原文态度
{attitude}

# 对话上下文（仅供理解背景，不要直接引用具体细节）
{context}"#;

// =========================================================
// Prompt 构建函数
// =========================================================

/// 构建阶段 1 候选枚举 Prompt。
///
/// 参数:
/// - `l1_formatted`: 格式化后的 L1 摘要列表，每条格式为 `[序号] YYYY-MM-DD summary (keywords: kw1, kw2)`
///
/// 返回:
/// - 完整 prompt 字符串。
pub fn build_event_candidate_prompt(l1_formatted: &str) -> String {
    EVENT_CANDIDATE_PROMPT.replace("{l1_summaries}", l1_formatted)
}

/// 构建阶段 1 候选枚举 Prompt，将"用户"替换为 persona 显示名称。
///
/// 参数:
/// - `l1_formatted`: 同 `build_event_candidate_prompt`。
/// - `persona_name`: persona 显示名称，用于替换 Prompt 中的"用户"。
/// - `other_persona_name`: 对话另一方的名称。`None` 表示未知（单方对话或不确定）。
pub fn build_event_candidate_prompt_for_persona(
    l1_formatted: &str,
    persona_name: &str,
    other_persona_name: Option<&str>,
) -> String {
    let mut prompt = build_event_candidate_prompt(l1_formatted).replace("用户", persona_name);
    if let Some(other) = other_persona_name {
        prompt.push_str(&persona_role_hint(persona_name, other));
    }
    prompt
}

/// 构建阶段 2 字段展开 Prompt。
///
/// 参数:
/// - `candidate_block`: 格式化后的候选块（标题 / 摘要 / 来源序号）。
/// - `candidate_count`: 候选条数，写入"逐条展开、不得增删"的数量约束。
/// - `l1_formatted`: 本簇格式化后的 L1 摘要列表。
///
/// 返回:
/// - 完整 prompt 字符串。
pub fn build_event_extraction_prompt(
    candidate_block: &str,
    candidate_count: usize,
    l1_formatted: &str,
) -> String {
    EVENT_EXTRACTION_PROMPT
        .replace("{candidate_count}", &candidate_count.to_string())
        .replace("{candidate_block}", candidate_block)
        .replace("{l1_summaries}", l1_formatted)
}

/// 构建阶段 2 字段展开 Prompt，将"用户"替换为 persona 显示名称。
///
/// 参数:
/// - 同 `build_event_extraction_prompt`。
/// - `persona_name`: persona 显示名称。
/// - `other_persona_name`: 对话另一方的名称。
///
/// 返回:
/// - 完整 prompt 字符串，所有"用户"已替换为 `persona_name`。
pub fn build_event_extraction_prompt_for_persona(
    candidate_block: &str,
    candidate_count: usize,
    l1_formatted: &str,
    persona_name: &str,
    other_persona_name: Option<&str>,
) -> String {
    let mut prompt = build_event_extraction_prompt(candidate_block, candidate_count, l1_formatted)
        .replace("用户", persona_name);
    if let Some(other) = other_persona_name {
        prompt.push_str(&persona_role_hint(persona_name, other));
    }
    prompt
}

/// 构建带补充上下文的阶段 2 字段展开 Prompt。
///
/// 参数:
/// - `candidate_block`: 格式化后的候选块。
/// - `candidate_count`: 候选条数。
/// - `l1_formatted`: 格式化后的 L1 摘要列表。
/// - `context_docs`: 补充上下文文档列表（来自 `ContextRetriever::retrieve_context`）。
///
/// 返回:
/// - 完整 prompt 字符串；上下文为空时不注入补充背景段落。
pub fn build_event_extraction_prompt_with_context(
    candidate_block: &str,
    candidate_count: usize,
    l1_formatted: &str,
    context_docs: &[crate::event::context_retriever::ContextDocument],
) -> String {
    let mut prompt = build_event_extraction_prompt(candidate_block, candidate_count, l1_formatted);

    if context_docs.is_empty() {
        return prompt;
    }

    // 追加补充上下文段落
    prompt.push('\n');
    prompt.push_str(CONTEXT_SECTION_HEADER);
    for doc in context_docs {
        let layer_label = if doc.layer == "l1" { "L1" } else { "L2" };
        let item = CONTEXT_ITEM_TEMPLATE
            .replace("{layer}", layer_label)
            .replace("{summary}", &doc.summary);
        prompt.push('\n');
        prompt.push_str(&item);
    }

    prompt
}

/// 构建带补充上下文的阶段 2 字段展开 Prompt，
/// 将"用户"替换为 persona 显示名称。
///
/// 参数:
/// - 同 `build_event_extraction_prompt_with_context`。
/// - `persona_name`: persona 显示名称。
/// - `other_persona_name`: 对话另一方的名称。
///
/// 返回:
/// - 完整 prompt 字符串，所有"用户"已替换为 `persona_name`。
pub fn build_event_extraction_prompt_with_context_for_persona(
    candidate_block: &str,
    candidate_count: usize,
    l1_formatted: &str,
    context_docs: &[crate::event::context_retriever::ContextDocument],
    persona_name: &str,
    other_persona_name: Option<&str>,
) -> String {
    let mut prompt = build_event_extraction_prompt_with_context(
        candidate_block,
        candidate_count,
        l1_formatted,
        context_docs,
    )
    .replace("用户", persona_name);

    if let Some(other) = other_persona_name {
        prompt.push_str(&persona_role_hint(persona_name, other));
    }

    prompt
}

/// 构建 paraphrase Prompt。
///
/// 参数:
/// - `attitude`: 态度的自然语言原文。
/// - `context`: 对话上下文（事件 summary + keywords），供 LLM 理解但不会直接引用。
///
/// 返回:
/// - 完整 paraphrase prompt 字符串。
pub fn build_paraphrase_prompt(attitude: &str, context: &str) -> String {
    PARAPHRASE_PROMPT
        .replace("{attitude}", attitude)
        .replace("{context}", context)
}

// =========================================================
// 内部辅助
// =========================================================

/// 生成双向对话的角色提示段落（注入 Prompt 尾部）。
///
/// 说明:
/// - 导入场景的 L1 摘要内嵌发送者标识，需提示 LLM 区分分析对象与对话另一方；
/// - 仅供 `*_for_persona` 构建函数在已知对方名称时追加。
fn persona_role_hint(persona_name: &str, other: &str) -> String {
    format!(
        "\n\n【当前分析对象的对话方：{other}】\
         \n以上 L1 摘要中嵌入的对话内容包含两方：{persona_name}（分析对象）和 {other}（对话另一方）。\
         \n提取事件时，请仔细区分每句话的发送者，确保事件的行为归属正确。\
         \n例如：\"{persona_name} 的消息\"应归属于分析对象，\"{other} 的消息\"应归属于对方。"
    )
}

// =========================================================
// 测试
// =========================================================

#[cfg(test)]
mod tests;
