//! crates/ramaria-service/src/chat/context.rs - Ramaria 生成上下文素材与提示装配
//!
//! 设计特点:
//! - 记忆召回走共用 `assemble_recall`（与在线管线同一份实现），返回记忆上下文 / 文档覆盖集合 /
//!   原文片段；嵌入缺失 / 无命中等降级由共用实现内部处理
//! - 条数配额随预算联动：按候选单元均长与脉络层有效预算估算 L1 / L2 / utt 条数
//! - 素材装载：脉络 / 行为 / 知识 / 示例四类素材，任一环节关闭或失败均静默降级（返回空素材）
//! - Prompt 装配：普通路径与统一注入池路径共用同一素材结构，协调结果回写记忆上下文
//!   （步骤实现在 `context/prompt`，本文件只保留召回与素材装载）
//! - 隐私：日志只记人格与长度口径，不记素材与提示词内容

use ramaria_core::config::RamariaConfig;
use ramaria_core::error::RamariaResult;
use ramaria_core::traits::{ChatMessage, StorageBackend};
use ramaria_core::types::{Message, MessageSource, now_ms};
use ramaria_memory::chat::{
    MemoryUnit, MemoryUnitKind, load_examples_for_input, load_narrative_material,
};
use ramaria_memory::recall::{
    RecallGates, RecallHit, RecallInput, RecallMemoryLayers, RecallOptions, RecallOutput,
    RetrieverSource, assemble_recall, assemble_recall_with,
};
use ramaria_memory::trace::RecallTrace;
use ramaria_memory::utt::builder::render_message_excerpt;
use uuid::Uuid;

use crate::engine::Engine;
use crate::types::{EvalChatOptions, EvalRecallItem, EvalRecallObservation};

mod prompt;

pub(crate) use prompt::{step_apply_token_budget, step_build_prompt, step_build_request};

// =========================================================
// 角色沉浸指令（对话路径可选注入）
// =========================================================

/// 角色沉浸指令标记（幂等判定与请求断言用）。
pub(super) const ROLE_IMMERSION_MARKER: &str = "【角色沉浸要求】";

/// 角色沉浸指令原文（`[backend].role_immersion` 为 system / user 时注入）。
pub(super) const ROLE_IMMERSION_DIRECTIVE: &str = r#"【角色沉浸要求】这段思考对方看不到，你必须先想清楚再开口：
1. 以角色第一人称思考：对方这句话什么意思、现在什么情境、我什么心情。
2. 定下这次要回几条、每条说什么，再逐条想措辞。
3. 开口前必须检查：分句是否都用「||」隔开、是否残留换行或逗号连缀、有没有把思考里的话写进回复；不合格就重写。"#;

// =========================================================
// 步骤实现：记忆召回与素材装载
// =========================================================

/// 步骤 6：记忆召回（共用 `assemble_recall`），返回记忆上下文 / 文档覆盖集合 / 原文片段 /
/// 评测观测 / 结构化召回单元。
///
/// 闸门口径:
/// - `memory_rag` 取 `[injection].memory_rag`（配置驱动）；
/// - `utt` = `[injection].utt` × `[utt].enabled` × 宿主策略 `allow_raw_text`；
/// - 摘要路两层（L1 + L2）全开；
/// - 评测选项存在时再与层掩码取交集（`memory_rag` 还要求 l1 / l2 至少一层开启）。
///
/// 参数:
/// - `eval`: 评测选项；`None` 走产品路径（不采集轨迹、刷新访问时间、两层全开）。
///
/// 返回:
/// - 产品路径第四项为 `None`；评测路径返回观测（条目 / 轨迹 / 体量，不含原文）；
///   第五项为脉络层结构化召回单元（L1/L2 摘要，正文与摘要路同格式；L1 命中在
///   片段闸门开启时另附一条 `L1Excerpt` 原文片段候选；预置上下文与空查询时为空）。
///
/// 说明:
/// - 条数配额在构造召回输入前解析：`l1/l2/rag_max_memories` 与 `utt.retrieve_top_k`
///   为 0 时按候选单元均长与预算估算（显式非 0 值优先）；
/// - L1 区间片段受 `[injection].utt` × `[utt].enabled` × 宿主策略 × 人格白名单 ×
///   `[utt].excerpt_max_chars` 联合约束；读取失败只降级为空片段，不阻塞生成；
/// - 预置上下文（评测 full-context 对照）：`preset_context` 为 `Some` 时直接作为记忆上下文
///   返回，不检索、不生成查询向量、不读写检索器；空串或全空白按无上下文处理；
/// - 索引未就绪时走存储直读 BM25 降级（不进构建路径、不改索引状态），
///   已加载时执行懒加载 / 代次刷新；构建失败只记 warn 并继续（首条消息不阻塞）；
/// - 其余降级（嵌入缺失 / 无命中 / 白名单外）由共用实现内部处理，返回空值。
pub(crate) async fn step_recall(
    engine: &Engine,
    storage: &dyn StorageBackend,
    config: &RamariaConfig,
    persona: &str,
    message: &str,
    eval: Option<&EvalChatOptions>,
) -> RamariaResult<(
    Option<String>,
    Vec<String>,
    Option<String>,
    Option<EvalRecallObservation>,
    Vec<MemoryUnit>,
)> {
    // 脉络层有效预算：评测 max_chars 覆盖配置键，未给时取配置键
    // （分层配额估算与摘要路裁剪共用同一预算口径）
    let effective_budget = eval
        .and_then(|options| options.max_chars)
        .map(|value| value as usize)
        .unwrap_or(config.retrieval.memory_layer_budget_chars);

    // 预置上下文（full-context 对照）：外部已拼好全量摘要，跳过检索 / 嵌入 / 检索器读写。
    // 判定须在空查询早退之前——该管线的固定问题文本可能被判空，不能当作无召回输入。
    if let Some(preset) = eval.and_then(|options| options.preset_context.as_deref()) {
        let (memory_context, _) = clip_memory(
            Some(preset.to_string()),
            None,
            Some(effective_budget),
            config.utt.max_block_chars as usize,
        );
        let observation =
            eval_observation(&[], RecallTrace::default(), memory_context.as_deref(), None);
        return Ok((
            memory_context,
            Vec::new(),
            None,
            Some(observation),
            Vec::new(),
        ));
    }

    // 无检索输入（主动生成的轻触达场景无锚点）：跳过召回，避免空查询触发嵌入调用；
    // 既有对话路径消息非空，行为不变
    if message.trim().is_empty() {
        tracing::debug!(persona = %persona, "查询为空，跳过记忆召回");
        return Ok((None, Vec::new(), None, None, Vec::new()));
    }

    // 索引未就绪时的首问降级：不进构建路径（不改索引状态），用存储直读 BM25 出召回；
    // 已加载路径沿用懒加载 / 代次刷新口径（构建失败只记 warn，检索按空记忆继续）。
    let slot = engine.retriever_slot();
    let fallback = if engine.is_retriever_loaded() {
        if let Err(e) = engine.ensure_index_loaded().await {
            tracing::warn!(error = %e, "索引加载失败，本次召回继续（可能无记忆注入）");
        }
        None
    } else {
        crate::index::fallback::bm25_only_retriever(engine, persona).await
    };
    let retriever = match fallback.as_ref() {
        Some(retriever) => crate::index::fallback::RecallRetriever::Fallback(retriever),
        None => crate::index::fallback::RecallRetriever::Slot(&slot),
    };

    // 条数配额：按候选单元均长与预算估算（显式非 0 值优先，0 才自动）。
    // 统计只做内存只读遍历，随检索器读锁一次性取出。
    let stats = retriever.with_retriever(|retriever| {
        retriever.map_or_else(Default::default, |retriever| retriever.candidate_stats())
    });
    let (retrieval, utt) = ramaria_memory::retriever::resolve_recall_quotas(
        &config.retrieval,
        &config.utt,
        &stats,
        effective_budget,
    );

    // 嵌入 provider 取快照后在锁外使用（缺失 → 共用召回内部降级为 BM25 + 关键词镜像）
    let embedding = engine.embedding_ref();
    let policy = engine.recall_policy();
    let keyword_mirror = engine.keyword_mirror();
    // 人格类型按 persona 行显式解析（行缺失 / 读取失败 → None，共用召回内部保守降级）
    let persona_kind = crate::recall::resolve_persona_kind(storage, persona).await;
    // 闸门与分层：产品路径与既有口径一致；评测路径再与层掩码取交集
    let (gates, memory_layers, as_of_ms, touch) = match eval {
        Some(options) => {
            let mask = options.mask;
            (
                RecallGates {
                    memory_rag: config.injection.memory_rag && (mask.l1 || mask.l2),
                    utt: config.injection.utt
                        && config.utt.enabled
                        && policy.allow_raw_text
                        && mask.utt,
                },
                RecallMemoryLayers {
                    l1: mask.l1,
                    l2: mask.l2,
                },
                options.as_of_ms,
                options.touch,
            )
        }
        None => (
            RecallGates {
                memory_rag: config.injection.memory_rag,
                utt: config.injection.utt && config.utt.enabled && policy.allow_raw_text,
            },
            RecallMemoryLayers::both(),
            // 在线管线不传查询时钟：衰减基准取 now，且不按未来过滤。
            None,
            true,
        ),
    };

    let input = RecallInput {
        retriever: &retriever,
        keyword_mirror: &*keyword_mirror,
        storage,
        embedding: embedding.as_deref(),
        query: message,
        persona_uid: Some(persona),
        persona_kind,
        retrieval: &retrieval,
        decay: &config.decay,
        utt: &utt,
        gates,
        memory_layers,
        now_ms: now_ms(),
        as_of_ms,
    };

    // L1 区间原文片段与 utt 通道同一套闸门：注入开关 + 原文策略 + 人格白名单 + 非零上限。
    // `gates.utt` 已含 `[injection].utt` / `[utt].enabled` / 宿主策略 / 评测掩码。
    let excerpt_allowed = gates.utt
        && config.utt.excerpt_max_chars > 0
        && persona_kind.is_some_and(|kind| config.utt.persona_kind_whitelist.contains(&kind));

    // 片段发言人名：仅在允许取片段时查库（关闭时用 uid，省一次查询）
    let persona_name = if excerpt_allowed {
        match storage.get_persona_by_uid(persona).await {
            Ok(Some(row)) if !row.name.trim().is_empty() => row.name,
            _ => persona.to_string(),
        }
    } else {
        persona.to_string()
    };

    // 轨迹生命周期：先声明再借出，装配结束后由观测接管（产品路径不采集）
    let mut trace = RecallTrace::default();
    let traced = eval.is_some();
    let recall = if traced {
        assemble_recall_with(
            input,
            RecallOptions {
                trace: Some(&mut trace),
                touch,
                utt_chunk_chars: eval.and_then(|options| options.utt_chunk_chars),
            },
        )
        .await
    } else {
        assemble_recall(input).await
    };

    // 注入预算：max_chars 只覆盖脉络层（摘要路）预算，不再决定原文上限；
    // 原文片段按 [utt].max_block_chars 独立裁剪，产品路径取配置键。
    let RecallOutput {
        memory_context,
        utt_context,
        hits,
        doc_labels,
        ..
    } = recall;
    let (memory_context, utt_context) = clip_memory(
        memory_context,
        utt_context,
        Some(effective_budget),
        config.utt.max_block_chars as usize,
    );

    let observation = traced.then(|| {
        eval_observation(
            &hits,
            trace,
            memory_context.as_deref(),
            utt_context.as_deref(),
        )
    });

    // 知识层去重参照：仅当 RAG 摘要真正注入时才消费覆盖集合
    let doc_labels = if memory_context.is_some() {
        doc_labels
    } else {
        Vec::new()
    };

    // 结构化召回单元：正文与摘要路同格式，分数取衰减后融合分；
    // L1 命中回查 L1 行（时段 / 氛围 / 实体槽位），并在片段闸门开启时按消息区间
    // 追加一条独立 `L1Excerpt` 候选（分数沿用该 L1 命中，与摘要同分参与贪心）。
    let max_summary_chars = config.retrieval.rag_max_summary_chars as usize;
    let excerpt_max_chars = config.utt.excerpt_max_chars as usize;
    let mut memory_units: Vec<MemoryUnit> = Vec::with_capacity(hits.len());
    for hit in &hits {
        let l1 = if hit.layer == "l1" {
            match parse_l1_hit_id(&hit.id) {
                Some(id) => match storage.get_memory_l1(id).await {
                    Ok(row) => row,
                    Err(e) => {
                        tracing::warn!(%e, "L1 行读取失败，本次按基础格式渲染");
                        None
                    }
                },
                None => None,
            }
        } else {
            None
        };

        if let Some(unit) = MemoryUnit::from_recall_hit_with_l1(hit, l1.as_ref(), max_summary_chars)
        {
            memory_units.push(unit);
        }

        if !excerpt_allowed {
            continue;
        }
        let Some(l1) = l1.as_ref() else { continue };
        let (Some(start), Some(end)) = (l1.start_msg_id, l1.end_msg_id) else {
            continue;
        };
        let messages = match storage
            .list_messages_between(l1.session_id, start, end)
            .await
        {
            Ok(messages) => messages,
            Err(e) => {
                tracing::warn!(%e, "L1 区间消息读取失败，跳过原文片段");
                continue;
            }
        };
        let text = render_message_excerpt(&messages, persona, &persona_name, excerpt_max_chars);
        if text.trim().is_empty() {
            continue;
        }
        memory_units.push(MemoryUnit {
            kind: MemoryUnitKind::L1Excerpt,
            id: format!("{}#excerpt", hit.id),
            text,
            score: hit.score,
            created_at: hit.created_at,
        });
    }

    Ok((
        memory_context,
        doc_labels,
        utt_context,
        observation,
        memory_units,
    ))
}

/// 从召回标识（`L1:{uuid}`）解析 L1 主键。
///
/// 说明:
/// - 检索侧同时存在大小写两种前缀（`L1:` / `l1:`），两者都接受；
/// - 非 L1 标识或 UUID 非法时返回 `None`（调用方按无 L1 元数据处理）。
fn parse_l1_hit_id(id: &str) -> Option<Uuid> {
    id.strip_prefix("L1:")
        .or_else(|| id.strip_prefix("l1:"))
        .and_then(|raw| Uuid::parse_str(raw).ok())
}

/// 裁剪记忆上下文与原文片段（两条路各自独立预算）。
///
/// 规则:
/// - 空白文本归一为 `None`；
/// - `memory_context` 仅在 `memory_budget = Some(n)` 时截到 `n` 字符；
///   `None` 表示不截断（保留产品"不截断"语义）；
/// - `utt_context` 始终按 `utt_budget` 截断，不从摘要预算里扣剩余；
///   `utt_budget = 0` 时返回 `None`；
/// - 按 Unicode 字符边界截断，不拆分 UTF-8。
fn clip_memory(
    memory_context: Option<String>,
    utt_context: Option<String>,
    memory_budget: Option<usize>,
    utt_budget: usize,
) -> (Option<String>, Option<String>) {
    let clip = |text: String| (!text.trim().is_empty()).then_some(text);

    let memory = memory_context
        .and_then(clip)
        .map(|text| match memory_budget {
            Some(budget) => text.chars().take(budget).collect::<String>(),
            None => text,
        });
    let utt = if utt_budget == 0 {
        None
    } else {
        utt_context
            .and_then(clip)
            .map(|text| text.chars().take(utt_budget).collect::<String>())
    };

    (memory.and_then(clip), utt.and_then(clip))
}

/// 由召回输出与轨迹组装评测观测（只记分层 / 标识 / 分数与体量，不含记忆原文）。
fn eval_observation(
    hits: &[RecallHit],
    trace: RecallTrace,
    memory_context: Option<&str>,
    utt_context: Option<&str>,
) -> EvalRecallObservation {
    let text_chars = |text: Option<&str>| text.map_or(0, |value| value.chars().count());
    let text_tokens = |text: Option<&str>| text.map_or(0, crate::estimate_tokens);
    EvalRecallObservation {
        items: hits
            .iter()
            .map(|hit| EvalRecallItem {
                layer: hit.layer.clone(),
                id: hit.id.clone(),
                score: hit.score,
            })
            .collect(),
        trace,
        context_chars: text_chars(memory_context),
        injected_tokens: text_tokens(memory_context) + text_tokens(utt_context),
        utt_chars: text_chars(utt_context),
    }
}

/// 步骤 8：脉络素材（跨会话近期摘要 + 最后活跃时间）。
///
/// 说明:
/// - 注入闸门 / 加权检索 / "最近 N 条"回退语义由记忆层单份实现承担；
/// - 评测掩码关闭脉络层时直接返回空素材（不检索、不读库）；
/// - 任何降级路径返回空素材而非错误（不阻塞生成）。
pub(crate) async fn step_load_narrative(
    engine: &Engine,
    storage: &dyn StorageBackend,
    config: &RamariaConfig,
    persona: &str,
    message: &str,
    eval: Option<&EvalChatOptions>,
) -> ramaria_memory::chat::NarrativeMaterial {
    if eval.is_some_and(|options| !options.mask.narrative) {
        return ramaria_memory::chat::NarrativeMaterial::default();
    }
    let retriever = engine.retriever_slot();
    load_narrative_material(
        storage,
        &*retriever,
        &config.retrieval,
        &config.decay,
        config.injection.narrative,
        persona,
        message,
    )
    .await
}

/// 步骤 9：行为层情境路由（合并主 / 次规则；关闭或失败返回 None）。
///
/// 说明:
/// - 路由输入取本轮 prompt 历史（查询构造只用角色与内容）；
/// - `[injection].behavior` 或 `[behavior].enabled` 关闭时不做任何查询；
/// - 评测掩码关闭行为层时同样直接返回 None（不读库、不调嵌入）。
pub(crate) async fn step_route_behavior(
    engine: &Engine,
    storage: &dyn StorageBackend,
    config: &RamariaConfig,
    persona: &str,
    session_id: Uuid,
    history: &[ChatMessage],
    eval: Option<&EvalChatOptions>,
) -> Option<ramaria_memory::behavior::MergedDecision> {
    if eval.is_some_and(|options| !options.mask.behavior) {
        return None;
    }
    if !config.injection.behavior || !config.behavior.enabled {
        return None;
    }

    let route_messages: Vec<Message> = history
        .iter()
        .map(|message| {
            Message::new(
                session_id,
                message.role,
                message.content.clone(),
                MessageSource::Local,
            )
        })
        .collect();

    // 嵌入 provider 取快照后在锁外使用（缺失 → 行为路由走无向量通道）
    let embedding = engine.embedding_ref();
    match ramaria_memory::behavior::orchestrate::route(
        storage,
        &config.behavior,
        embedding.as_deref(),
        persona,
        &route_messages,
    )
    .await
    {
        Ok(result) if result.matched => result.primary.as_ref().map(|primary| {
            ramaria_memory::behavior::merge_route_targets(primary, &result.secondary)
        }),
        // 未命中 → 静默降级（不注入行为块）
        Ok(_) => None,
        Err(e) => {
            tracing::warn!(persona = %persona, error = %e, "行为情境路由失败，静默降级不注入行为块");
            None
        }
    }
}

/// 步骤 10：知识层判定器检索（关闭 / 未命中 / 失败 → 空，不注入知识块）。
///
/// 说明:
/// - 评测掩码关闭知识层时直接返回空集（不调判定器、不读库）。
pub(crate) async fn step_load_knowledge(
    storage: &dyn StorageBackend,
    config: &RamariaConfig,
    persona: &str,
    message: &str,
    eval: Option<&EvalChatOptions>,
) -> Vec<ramaria_core::types::PersonaFact> {
    if eval.is_some_and(|options| !options.mask.knowledge) {
        return Vec::new();
    }
    if config.injection.knowledge && config.knowledge.auto_fact_detect {
        ramaria_memory::fact::retriever::load_knowledge_facts_for_query(
            storage,
            &config.knowledge,
            persona,
            message,
        )
        .await
    } else {
        Vec::new()
    }
}

/// 步骤 11：示例预选（常驻；注入闸门关闭 → 空）。
///
/// 说明:
/// - 评测掩码关闭示例层时直接返回空集（不读库、不预选）。
pub(crate) async fn step_load_examples(
    storage: &dyn StorageBackend,
    config: &RamariaConfig,
    persona: &str,
    eval: Option<&EvalChatOptions>,
) -> Vec<ramaria_core::types::PersonaExample> {
    if eval.is_some_and(|options| !options.mask.examples) {
        return Vec::new();
    }
    if config.injection.examples {
        load_examples_for_input(storage, &config.examples, Some(persona)).await
    } else {
        Vec::new()
    }
}

// =========================================================
// 单元测试
// =========================================================

#[cfg(test)]
mod tests {
    use super::clip_memory;

    /// 摘要预算只裁摘要路：原文 600 字符不被 800 预算影响。
    #[test]
    fn memory_budget_clips_summary_only() {
        let memory = "摘".repeat(1000);
        let utt = "原".repeat(600);
        let (memory, utt) = clip_memory(Some(memory), Some(utt), Some(800), 1500);
        assert_eq!(memory.map_or(0, |text| text.chars().count()), 800);
        assert_eq!(utt.map_or(0, |text| text.chars().count()), 600);
    }

    /// 原文按 utt_budget 独立截断，摘要不受影响。
    #[test]
    fn utt_budget_clips_utt_only() {
        let memory = "摘".repeat(300);
        let utt = "原".repeat(600);
        let (memory, utt) = clip_memory(Some(memory), Some(utt), Some(800), 50);
        assert_eq!(memory.map_or(0, |text| text.chars().count()), 300);
        assert_eq!(utt.map_or(0, |text| text.chars().count()), 50);
    }

    /// 摘要预算 None：摘要原样保留，原文仍按 utt_budget 截断。
    #[test]
    fn none_memory_budget_keeps_summary() {
        let memory = "摘".repeat(1200);
        let utt = "原".repeat(600);
        let (memory, utt) = clip_memory(Some(memory), Some(utt), None, 200);
        assert_eq!(memory.map_or(0, |text| text.chars().count()), 1200);
        assert_eq!(utt.map_or(0, |text| text.chars().count()), 200);
    }
}
