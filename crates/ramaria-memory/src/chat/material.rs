//! crates/ramaria-memory/src/chat/material.rs - System Prompt 装配素材加载
//!
//! 设计特点:
//! - 装配素材加载：persona 结构化画像 / 事实 / 性格 / 示例 / 自动风格规则 / 近期状态 / 知识层去重
//! - 近期状态：消费开关开启时按窗口 L1 效价时序判定，中性 / 无样本 / 失败降级为不注入
//! - 普通装配路径：结构化素材走装配器，纯文本降级（无 persona / 冷启动）原样返回
//! - 冷启动兜底：persona 无结构化画像时经 persona.toml 组装基础 prompt（DB 配置优先，文件系统回退）
//! - 知识层去重：RAG 覆盖剔除 / 角色层重复剔除，层间仲裁（默认关闭）追加内容级去重
//! - 安全约束：不记录完整 prompt 或用户消息；日志只记数量与计数

use ramaria_core::config::{InjectionGate, LayerDedupConfig};
use ramaria_core::traits::StorageBackend;
use ramaria_core::types::{PersonaExample, PersonaFact, ProfileField};

use crate::behavior::MergedDecision;
use crate::init::resolve_chat_style_rules;
use crate::prompt::builder::{
    BuiltPrompt, ProactivePromptContext, PromptConfig, PromptContext, assemble_prompt_with_memory,
};
use crate::prompt::memory_select::MemoryUnit;

use super::persona_fallback::load_persona_toml_prompt;
use super::recent_state;
use super::time::now_timestamp_str;

// =========================================================
// 装配素材（共享加载，供普通/协调装配消费）
// =========================================================

/// 回复分段格式（按出站通道声明）。
///
/// 变体:
/// - `Pipe`: 多气泡契约（`||` 分隔；桌面等自渲染通道）；
/// - `Newline`: 即时通讯平台通道（提示词追加通道声明段；分条契约为 `||`，
///   出站由通道逐段分次发送）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentStyle {
    Pipe,
    Newline,
}

/// 通道分段格式声明段（出站为即时通讯平台时追加在回复规则之后）。
///
/// 语义:
/// - 声明分条契约覆盖前述的分隔符号约定；
/// - 分条必须用「||」分隔，平台侧逐条分别发送；换行不会被拆成两条。
pub const CHANNEL_SEGMENT_DECLARATION: &str = "\
通道格式要求（覆盖上文的分条约定）:\n\
本条回复是直接发送到即时通讯平台的内容：分条必须用「||」分隔，平台侧逐条分别发送；\n\
回复中如非必要不得出现换行，换行不会被拆成两条；本要求优先于上文的格式约定。";

/// 群聊多人对话说明段（社交通道群聊时追加在通道分段声明之后）。
///
/// 语义:
/// - 声明本条对话发生在多人群聊中，历史消息里以「名字：」开头的是不同的其他人；
/// - 没有该前缀的消息与 assistant 消息均属本机侧（同一人）；
/// - 直接说话即可，不要给自己加「名字：」前缀。
pub const CHANNEL_GROUP_DECLARATION: &str = "\
群聊说明:\n\
本条对话发生在多人群聊中，历史消息里以「名字：」开头的是不同的其他人；\n\
没有前缀的消息与你的发言属于同一人（你自己）。直接说话即可，不要给自己加「名字：」前缀。";

/// 表情发送声明段（出站为即时通讯平台时追加在通道分段声明之后）。
///
/// 语义:
/// - 需要发表情表达情绪时在回复末尾写一个「[表情: 关键词]」标记；
/// - 系统按关键词匹配本地表情资产随消息发出；无合适表情时不写该标记。
pub const CHANNEL_STICKER_DECLARATION: &str = "\
表情发送:\n\
想发个表情表达情绪时，在回复末尾单独写一个「[表情: 关键词]」标记（关键词如 开心、无奈、摸鱼）；系统会挑一个对应的表情随消息发出。没有合适的表情就不要写这个标记。";

/// 已加载的 System Prompt 装配素材。
///
/// 职责:
/// - 承载普通装配（`build_system_prompt`）与调用方协调装配共享的 persona 数据加载结果。
///
/// 状态:
/// - `Plain`: 纯文本 prompt（无 persona / persona.toml 冷启动兜底），无可协调注入块。
/// - `Structured`: 结构化装配上下文（装箱压缩枚举体积；可经 `render_prompt_parts`
///   拆分为固定骨架 + 注入块）。
pub enum LoadedPromptMaterial {
    /// 纯文本 prompt（无 persona / persona.toml 冷启动兜底），无可协调注入块。
    Plain(String),
    /// 结构化装配上下文（装箱压缩枚举体积；可经 `render_prompt_parts`
    /// 拆分为固定骨架 + 注入块）。
    Structured(Box<PromptContext>, PromptConfig),
}

/// 近期状态消费配置（提示词注入侧）。
///
/// 职责:
/// - 收拢近期状态（心情）的消费开关与统计窗口，由调用方按宿主配置传入。
///
/// 字段约定:
/// - `enabled`: 消费开关（缺省不启用，注入侧显式开启）；
/// - `window_days`: 统计窗口（天）。
#[derive(Debug, Clone, Copy)]
pub struct RecentStateConfig {
    /// 消费开关（缺省不启用）
    pub enabled: bool,
    /// 统计窗口（天）
    pub window_days: u32,
}

impl Default for RecentStateConfig {
    /// 创建缺省近期状态配置。
    ///
    /// 返回:
    /// - `enabled=false`、窗口 7 天（不启用时窗口不参与加载）。
    fn default() -> Self {
        Self {
            enabled: false,
            window_days: 7,
        }
    }
}

/// 素材加载层掩码（按层关闭 persona 侧素材，评测消融专用）。
///
/// 字段约定:
/// - `facts`: 是否加载角色层「关于对方」事实；
/// - `traits`: 是否加载性格标签；
/// - `plain_fallback`: facts 与 traits 均为空时是否回退 persona.toml 纯文本 prompt。
///
/// 说明:
/// - 默认三项全开，与产品路径逐字段一致；
/// - 关闭只影响加载与冷启动回退判定：不查库、取空集，渲染路径不变（空集由 builder 省略对应段）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaterialLoadMask {
    pub facts: bool,
    pub traits: bool,
    pub plain_fallback: bool,
}

impl Default for MaterialLoadMask {
    /// 默认全开（产品口径：按 persona 结构化画像装配）。
    fn default() -> Self {
        Self {
            facts: true,
            traits: true,
            plain_fallback: true,
        }
    }
}

/// System Prompt 装配素材加载的完整输入集合。
///
/// 职责:
/// - 把素材加载所需的人格数据、检索产物、注入闸门与去重配置收拢为单一入参，
///   供普通装配与调用方协调装配复用。
///
/// 字段约定:
/// - `persona_uid`: 人格标识（None 表示 rama 自身，回退 "rama-0001"）。
/// - `recent_summaries`: 近期 L1 摘要列表（预格式化文本，时间降序）。
/// - `last_active_at`: 最后活跃时间字符串（YYYY-MM-DD HH:MM 格式）。
/// - `utt_context`: utt 原文片段（已按预算裁剪渲染；None 表示不注入）。
/// - `bridge_context`: 桥接内容（上一会话尾部原文，已按预算截断；None 表示不注入）。
/// - `behavior_decision`: 行为层路由合并决策（None = 未命中/关闭，不注入行为块）。
/// - `examples`: 已选好的 Few-shot 示例（由 `load_examples_for_input` 风格代表性选取后传入；
///   常驻注入，不依赖记忆命中）。
/// - `max_examples`: examples 注入上限（来自生效配置 `examples.max_examples`，
///   由调用方传入以支持配置覆盖的探针场景）。
/// - `knowledge_facts`: 知识层判定器命中的 active facts（装配前经 RAG 覆盖/角色层去重，
///   空集不产生段落）。
/// - `rag_covered_labels`: RAG 摘要实际注入的文档 label 集合（`L1:{uuid}`/`L2:{id}`）。
///   知识层去重消费：同一事实已由 RAG 摘要文本覆盖则不重复注入（兜底语义不失效）。
///   空集合 = RAG 未注入/闸门关闭 → 知识卡片不去重（回退既有兜底行为）。
/// - `knowledge_budget_chars`: 知识块渲染预算（对齐 core `[knowledge].injection_budget_chars`；
///   `None` 使用 prompt 层默认预算）。
/// - `memory_budget_chars`: 脉络层字符预算；`None` 表示回退 `LayerBudgetConfig` 缺省。
/// - `injection`: 注入层运行时间门（逐层控制 prompt 注入，探针消融专用）。
/// - `style_enabled`: 表达层风格子系统总开关（`[style].enabled`，主配置而非闸门）。
///   关闭时自动风格规则不加载（风格子系统"不统计/不注入"口径），与既有装配行为一致。
/// - `rag_text`: RAG 摘要实际注入文本（`memory_context`；`None` = RAG 未注入）。
///   层间仲裁开启时作为"保留参照"做内容级判重（RAG 摘要为主）。
/// - `layer_dedup`: 层间证据去重与冲突仲裁配置（`[layer_dedup]`；默认关闭 =
///   回退既有引用级去重，prompt 输出与既有版本逐字段等价）。
/// - `segment_style`: 回复分段格式（`Pipe` = 沿用多气泡契约；`Newline` =
///   即时通讯平台通道，回复规则后追加通道声明段）。
/// - `group_conversation`: 社交通道群聊标记（`Newline` 且为群聊时追加群聊说明段）。
/// - `recent_state`: 近期状态消费配置（开关关闭时不查询、不注入）。
/// - `material`: 素材加载层掩码（关闭的层不查库、取空集；默认全开）。
/// - `memory_units`: 脉络层结构化候选（召回单元由服务层生成、脉络单元由
///   `load_narrative_material` 产出）；空集回退既有脉络层渲染。
pub struct PromptMaterialInputs<'a> {
    /// 人格标识（None 表示 rama 自身）。
    pub persona_uid: Option<&'a str>,
    /// 近期 L1 摘要列表（预格式化文本）。
    pub recent_summaries: &'a [String],
    /// 最后活跃时间字符串。
    pub last_active_at: Option<&'a str>,
    /// utt 原文片段（None 表示不注入）。
    pub utt_context: Option<&'a str>,
    /// 桥接内容（None 表示不注入）。
    pub bridge_context: Option<&'a str>,
    /// 行为层路由合并决策（None = 未命中/关闭）。
    pub behavior_decision: Option<MergedDecision>,
    /// 已选好的 Few-shot 示例。
    pub examples: Vec<PersonaExample>,
    /// examples 注入上限。
    pub max_examples: usize,
    /// 知识层判定器命中的 active facts。
    pub knowledge_facts: Vec<PersonaFact>,
    /// RAG 摘要实际注入的文档 label 集合。
    pub rag_covered_labels: &'a [String],
    /// 知识块渲染预算（None = prompt 层默认预算）。
    pub knowledge_budget_chars: Option<usize>,
    /// 脉络层字符预算（None = 回退 `LayerBudgetConfig` 缺省）。
    pub memory_budget_chars: Option<usize>,
    /// 注入层运行时间门。
    pub injection: &'a InjectionGate,
    /// 表达层风格子系统总开关（`[style].enabled`）。
    pub style_enabled: bool,
    /// RAG 摘要实际注入文本（None = RAG 未注入）。
    pub rag_text: Option<&'a str>,
    /// 层间证据去重与冲突仲裁配置。
    pub layer_dedup: &'a LayerDedupConfig,
    /// 回复分段格式（按出站通道声明）。
    pub segment_style: SegmentStyle,
    /// 社交通道群聊标记（`Newline` 且为群聊时追加群聊说明段）。
    pub group_conversation: bool,
    /// 近期状态消费配置（提示词近期状态行；关闭 / 无样本 / 中性 → 不注入）。
    pub recent_state: RecentStateConfig,
    /// 主动生成场景上下文（None = 非主动生成，Prompt 不产生主动段）。
    pub proactive: Option<ProactivePromptContext>,
    /// 素材加载层掩码（默认全开）。
    pub material: MaterialLoadMask,
    /// 脉络层结构化候选（空集 = 回退既有脉络层渲染）。
    pub memory_units: &'a [MemoryUnit],
}

// =========================================================
// 装配素材加载
// =========================================================

/// 加载 System Prompt 装配素材（普通 / 协调装配共享）。
///
/// 流程:
/// 1. 从 storage 加载当前 persona 的数据（persona/facts/traits/examples）；
///    facts / traits 受 `inputs.material` 掩码控制，关闭时不查库、取空集。
/// 2. 注入近期 L1 摘要（跨 session 上下文）和最后活跃时间。
/// 3. 返回结构化上下文（`Structured`）或纯文本降级（`Plain`）。
///    - 无 persona → `Plain`（默认 Ramaria prompt）。
///    - persona 存在但 facts/traits 均为空、掩码允许且 persona.toml 可用 → `Plain`（冷启动）。
///    - 其余 → `Structured(ctx, config)`（由调用方选择普通/协调装配）。
///
/// 参数:
/// - `storage`: 存储后端。
/// - `inputs`: 装配素材输入集合（字段语义见 `PromptMaterialInputs`）。
///
/// 降级策略:
/// - storage 读取失败 → 记录 warn 日志，使用空数据继续。
/// - persona 不存在 → 使用默认 Ramaria 身份 prompt。
/// - facts/traits/examples 为空 → 对应 Block 自动省略（由 builder 处理）。
/// - recent_summaries 为空 → Block C1 显示"首次对话"提示。
/// - behavior_decision=None → 行为块不注入（静默降级）。
///
/// 安全约束:
/// - 不在此处写入 system prompt 到日志（完整 prompt 仅发送到 LLM）。
pub async fn load_prompt_material(
    storage: &dyn StorageBackend,
    inputs: &PromptMaterialInputs<'_>,
) -> LoadedPromptMaterial {
    let actual_uid = inputs.persona_uid.unwrap_or("rama-0001");

    // 尝试加载 persona 数据
    let persona = match storage.get_persona_by_uid(actual_uid).await {
        Ok(Some(p)) => Some(p),
        Ok(None) => {
            tracing::debug!(%actual_uid, "persona 不存在，使用默认 prompt");
            None
        }
        Err(e) => {
            tracing::warn!(%actual_uid, %e, "加载 persona 失败，使用默认 prompt");
            None
        }
    };

    // 有 persona 数据时使用 5-Block 装配器
    if let Some(ref p) = persona {
        // 加载关联数据（各独立调用，失败单独降级）；
        // 素材层掩码关闭时不查库、直接取空集（渲染路径不变）
        let facts = if inputs.material.facts {
            storage
                .list_facts_by_persona(&p.uid, ProfileField::BasicInfo)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!(persona_uid = %p.uid, %e, "加载 facts 失败，跳过");
                    Vec::new()
                })
        } else {
            Vec::new()
        };

        let traits = if inputs.material.traits {
            storage
                .list_traits_by_persona(&p.uid)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!(persona_uid = %p.uid, %e, "加载 traits 失败，跳过");
                    Vec::new()
                })
        } else {
            Vec::new()
        };

        // 自动风格规则（表达层）：仅 [style].enabled 且注入闸门开启时加载
        // （探针消融关闭表达层时跳过加载）；
        // 数据不足/无显著项 → None（不注入，prompt 不含自动风格规则）
        let style_rule_text = if inputs.style_enabled && inputs.injection.speaking_style {
            crate::style::orchestrate::load_style_rule(storage, &p.uid)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!(persona_uid = %p.uid, %e, "加载自动风格规则失败，跳过");
                    None
                })
        } else {
            None
        };

        // 近期状态（心情）：消费开关开启时按窗口内的 L1 效价时序判定；
        // 关闭 / 无样本 / 中性 / 查询失败 → None（不注入，prompt 与既有语义等价）
        let recent_mood = if inputs.recent_state.enabled {
            recent_state::load(storage, &p.uid, inputs.recent_state.window_days).await
        } else {
            None
        };

        // examples 由调用方预选后传入：
        // 注入侧按话题/情绪/长度评分轮换，并在记忆检索未命中时作风格兜底。

        // 冷启动兜底：facts/traits 均为空时，尝试加载 persona.toml
        // 优先从 DB persona.config 读取，其次回退到文件系统；
        // 掩码关闭该回退时保持结构化装配（空集段由 builder 省略）
        if inputs.material.plain_fallback && facts.is_empty() && traits.is_empty() {
            if let Some(prompt) = load_persona_toml_prompt(p.config.as_deref()) {
                tracing::info!("使用 persona.toml 加载的系统 prompt（无结构化画像）");
                return LoadedPromptMaterial::Plain(prompt);
            }
        }

        // 知识层注入去重：RAG 摘要为主召回路径、断言知识为兜底。
        // 装配前剔除两类重复——① 来源文档已进入 RAG 覆盖集合的事实（同一事实已由
        // 摘要文本提供）；② 与角色层关于对方区同 id 的记录（角色区已展示，取后者去重）。
        // 无来源引用（手工/冷启动等）或 RAG 未覆盖的事实保留，兜底注入不失效。
        //
        // `[layer_dedup]` 开启（默认关闭 = 回退既有引用级去重路径）时，在引用级之上
        // 追加内容级去重与冲突仲裁（layer_guard）：剔除与角色区/RAG 摘要文本/行为规则
        // 内容级重复的知识卡片，产出保留方引用（证据可追溯，日志不含原文）。
        let knowledge_facts = if inputs.knowledge_facts.is_empty() {
            inputs.knowledge_facts.clone()
        } else if inputs.layer_dedup.enabled {
            use crate::prompt::layer_guard::{
                LayerGuardInput, RetentionKind, RetentionReference, arbitrate_fact_layers,
            };
            let covered: std::collections::HashSet<String> =
                inputs.rag_covered_labels.iter().cloned().collect();
            // 保留参照：RAG 摘要文本（RAG 为主）+ 行为规则 reaction（行为层优先）
            let mut references: Vec<RetentionReference> = Vec::with_capacity(2);
            if let Some(rag) = inputs.rag_text.map(str::trim).filter(|s| !s.is_empty()) {
                references.push(RetentionReference {
                    kind: RetentionKind::RagSummary,
                    text: rag,
                });
            }
            if let Some(reaction) = inputs
                .behavior_decision
                .as_ref()
                .and_then(|d| d.primary_rule.reaction.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                references.push(RetentionReference {
                    kind: RetentionKind::BehaviorRule,
                    text: reaction,
                });
            }
            let outcome = arbitrate_fact_layers(
                &LayerGuardInput {
                    knowledge: &inputs.knowledge_facts,
                    role: &facts,
                    references: &references,
                    rag_covered_labels: &covered,
                },
                true,
            );
            if !outcome.traces.is_empty() {
                // 只记计数/原因类别/保留方引用，不记原文全文（隐私红线）
                tracing::debug!(
                    persona_uid = %p.uid,
                    before = inputs.knowledge_facts.len(),
                    after = outcome.knowledge_facts.len(),
                    reasons = ?outcome
                        .traces
                        .iter()
                        .map(|t| t.reason.as_str())
                        .collect::<Vec<_>>(),
                    kept_refs = ?outcome
                        .traces
                        .iter()
                        .map(|t| t.kept_ref.as_str())
                        .collect::<Vec<_>>(),
                    "层间证据去重与冲突仲裁已应用"
                );
            }
            outcome.knowledge_facts
        } else {
            let covered: std::collections::HashSet<String> =
                inputs.rag_covered_labels.iter().cloned().collect();
            let deduped = crate::fact::retriever::dedup_knowledge_facts(
                &inputs.knowledge_facts,
                &covered,
                &facts,
            );
            if deduped.len() != inputs.knowledge_facts.len() {
                tracing::debug!(
                    persona_uid = %p.uid,
                    before = inputs.knowledge_facts.len(),
                    after = deduped.len(),
                    "知识层注入去重（RAG 覆盖/角色层重复剔除）"
                );
            }
            deduped
        };

        // 回复规则：显式 E_rules 优先，缺省用共享规则（与 Stage 路径同一口径）；
        // 陈述档由 builder 门控回退中性默认。通道出站为即时通讯平台时，
        // 在规则后依次追加分条格式声明段（分条契约为 `||`）与表情发送声明段；
        // 群聊时再追加群聊说明段（管道形态零变化）。
        let chat_style_rules = {
            let base = resolve_chat_style_rules(p.config.as_deref());
            match inputs.segment_style {
                SegmentStyle::Pipe => base,
                SegmentStyle::Newline => {
                    let mut text = format!("{base}\n\n{CHANNEL_SEGMENT_DECLARATION}");
                    text.push_str("\n\n");
                    text.push_str(CHANNEL_STICKER_DECLARATION);
                    if inputs.group_conversation {
                        text.push_str("\n\n");
                        text.push_str(CHANNEL_GROUP_DECLARATION);
                    }
                    text
                }
            }
        };

        let ctx = PromptContext {
            persona: Some(p.clone()),
            facts,
            traits,
            examples: inputs.examples.clone(),
            // memory_context 由调用方在 ChatRequest 中单独注入，不在此处拼入
            memory_context: None,
            // 脉络层结构化候选（空集 = 回退既有脉络层渲染）
            memory_units: inputs.memory_units.to_vec(),
            // 跨 session 上下文: 近期 L1 摘要 + 最后活跃时间
            recent_session_summaries: inputs.recent_summaries.to_vec(),
            last_active_at: inputs.last_active_at.map(|s| s.to_string()),
            knowledge_boundary: None,
            current_time_str: Some(now_timestamp_str()),
            weather: None,
            // 回复规则：显式 E_rules 优先，缺省用共享规则（与 Stage 路径同一口径）；
            // 陈述档由 builder 门控回退中性默认。
            chat_style_rules: Some(chat_style_rules),
            // utt 原文片段（检索层已按白名单与预算过滤，None 表示不注入）
            utt_context: inputs.utt_context.map(|s| s.to_string()),
            // 桥接内容（桥接层已按白名单与预算过滤，None 表示未启用）
            bridge_context: inputs.bridge_context.map(|s| s.to_string()),
            // 行为层路由决策（None = 未命中/关闭）
            behavior_decision: inputs.behavior_decision.clone(),
            // 知识层 active 事实（判定器命中后由调用方检索传入，装配前已
            // 按 RAG 覆盖/角色层去重；空 = 关闭/未命中/全部去重 → prompt 不含知识块）
            knowledge_facts,
            // 自动风格规则（None = 风格关闭/数据不足 → prompt 不含自动风格规则）
            style_rule_text,
            // 近期状态（None = 关闭/无样本/中性 → prompt 不含近期状态行）
            recent_mood,
            // 主动生成场景（None = 非主动路径 → prompt 不含主动段）
            proactive_context: inputs.proactive.clone(),
        };

        // examples.max_examples 经配置传播，
        // 与 `load_examples_for_input` 的预选上限保持一致（双闸门）。
        // 注入闸门映射（探针消融）：把 InjectionGate 逐子段翻译为 PromptConfig
        // 渲染开关——行为/知识在数据层已置空（behavior_decision/knowledge_facts），
        // 此处只需表达层、记忆块与全局体裁（基调）的渲染开关。
        let config = PromptConfig {
            max_examples: inputs.max_examples,
            include_examples: inputs.injection.examples,
            include_speaking_style: inputs.injection.speaking_style,
            include_narrative: inputs.injection.narrative,
            include_memory_rag: inputs.injection.memory_rag,
            include_utt: inputs.injection.utt,
            include_bridge: inputs.injection.bridge,
            // 全局说话方式（体裁约束，非记忆层）：默认开，probe 的
            // statement 档经闸门关闭（陈述/知识表述语域对照）。
            include_social_tone: inputs.injection.social_tone,
            // 知识块渲染预算接线：core [knowledge].injection_budget_chars
            // 默认 800 → Some(800)，与 layers 默认预算一致（行为等价）；显式值生效。
            knowledge_block_max_chars: inputs.knowledge_budget_chars,
            // 脉络层预算接线：服务层注入 [retrieval].memory_layer_budget_chars；
            // None 时回退 LayerBudgetConfig 缺省预算。
            memory_layer_budget_chars: inputs.memory_budget_chars,
            ..Default::default()
        };
        tracing::debug!(
            persona_uid = %p.uid,
            facts = ctx.facts.len(),
            traits = ctx.traits.len(),
            examples = ctx.examples.len(),
            "四层 System Prompt 素材已加载"
        );
        return LoadedPromptMaterial::Structured(Box::new(ctx), config);
    }

    // 降级：默认 Ramaria 基础 prompt
    tracing::info!("使用默认 Ramaria System Prompt（无 persona 数据）");
    LoadedPromptMaterial::Plain(format!(
        "你是 Ramaria，一个具有记忆能力、善解人意的 AI 助手。\n\
         你可以记住与用户的对话历史，并在后续对话中引用这些记忆。\n\
         请用自然、友好的语气回复用户。如果用户提到之前聊过的内容，\
         请结合记忆上下文给出更有针对性的回复。\n\
         当前时间：{}",
        now_timestamp_str()
    ))
}

// =========================================================
// 普通装配路径
// =========================================================

/// 构建 System Prompt（普通装配路径）。
///
/// 说明:
/// - 消费 `load_prompt_material`：结构化素材走 `assemble_prompt`，
///   纯文本降级（无 persona / 冷启动）原样返回。
/// - 只取系统提示，丢弃 `memory_context` 通道（需要两路结果时用
///   [`build_system_prompt_with_memory`]）。
///
/// 参数:
/// - `storage`: 存储后端。
/// - `inputs`: 装配素材输入集合（字段语义见 `PromptMaterialInputs`）。
///
/// 返回:
/// - 可直接用于 LLM 请求的 System Prompt 文本。
pub async fn build_system_prompt(
    storage: &dyn StorageBackend,
    inputs: &PromptMaterialInputs<'_>,
) -> String {
    build_system_prompt_with_memory(storage, inputs)
        .await
        .system_prompt
}

/// 构建 System Prompt 与记忆层召回文本（普通装配路径）。
///
/// 说明:
/// - 结构化素材经 `assemble_prompt_with_memory` 产出两路结果：系统提示承载
///   脉络/原文/桥接，`memory_context` 承载选择后的 L1/L2 召回文本；
/// - 纯文本降级（无 persona / 冷启动）只返回系统提示，`memory_context` 为 `None`
///   （降级路径没有结构化上下文可承载候选）。
///
/// 参数:
/// - `storage`: 存储后端。
/// - `inputs`: 装配素材输入集合（字段语义见 `PromptMaterialInputs`）。
///
/// 返回:
/// - `BuiltPrompt { system_prompt, memory_context }`。
pub async fn build_system_prompt_with_memory(
    storage: &dyn StorageBackend,
    inputs: &PromptMaterialInputs<'_>,
) -> BuiltPrompt {
    match load_prompt_material(storage, inputs).await {
        LoadedPromptMaterial::Plain(prompt) => BuiltPrompt {
            system_prompt: prompt,
            memory_context: None,
        },
        LoadedPromptMaterial::Structured(ctx, config) => assemble_prompt_with_memory(&ctx, &config),
    }
}
