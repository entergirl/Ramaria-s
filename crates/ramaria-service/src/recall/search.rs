//! crates/ramaria-service/src/recall/search.rs - 检索模式分层装配与预算裁剪
//!
//! 设计特点:
//! - 记忆层（L1/L2）走共用召回实现 `assemble_recall_with`（与在线管线同一份代码，按需采集轨迹）
//! - 条数配额随预算联动：0 值按键值语义按候选均长估算，显式非 0 值优先
//! - 分层装配顺序即注入优先级：行为 > 知识 > 表达 > 脉络 > 画像 > 记忆 > 原文
//! - 记忆条目按 include 逐层过滤，保证"未请求的分层不出现"
//! - 预算裁剪：context 按字符边界截断、items 按条数上限截断，均标记 stats.truncated
//! - 嵌入 provider 取快照后在锁外使用（未配置 → 向量通道降级，走 BM25 + 关键词镜像）
//! - 索引降级：未就绪时用存储直读 BM25 出召回（不触发构建、不改索引状态）；
//!   已加载时沿用懒加载 + 代次刷新口径

use ramaria_core::error::RamariaResult;
use ramaria_core::types::now_ms;
use ramaria_memory::recall::{
    RecallGates, RecallInput, RecallMemoryLayers, RecallOptions, RetrieverSource,
    assemble_recall_with,
};
use ramaria_memory::trace::RecallTrace;

use crate::engine::Engine;
use crate::types::{RecallItem, RecallLayer, RecallMode, RecallResult, RecallStats};

use super::layers::{
    behavior_layer, iso_time, knowledge_layer, narrative_layer, style_layer, trait_layer,
};
use super::policy::RecallPolicy;

// =========================================================
// 检索模式
// =========================================================

/// 检索模式：记忆层共用召回 + 其余分层装配。
///
/// 参数:
/// - `as_of_ms`: 查询时钟（Unix 毫秒）；`None` = 产品路径（衰减基准取当前时间、不按未来过滤）。
#[allow(clippy::too_many_arguments)]
pub(super) async fn search(
    engine: &Engine,
    policy: &RecallPolicy,
    persona: &str,
    include: &[RecallLayer],
    query: &str,
    max_items: usize,
    max_chars: usize,
    as_of_ms: Option<i64>,
    trace: Option<&mut RecallTrace>,
) -> RamariaResult<RecallResult> {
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

    let config = engine.config();
    let wants = |layer: RecallLayer| include.contains(&layer);

    // 条数配额：按候选单元均长与预算估算（显式非 0 值优先，0 才自动）。
    // 预算取本次召回上下文字符上限；0 表示未指定，回退脉络层配置键。
    let memory_budget_chars = if max_chars == 0 {
        config.retrieval.memory_layer_budget_chars
    } else {
        max_chars
    };
    let stats = retriever.with_retriever(|retriever| {
        retriever.map_or_else(Default::default, |retriever| retriever.candidate_stats())
    });
    let (retrieval, utt) = ramaria_memory::retriever::resolve_recall_quotas(
        &config.retrieval,
        &config.utt,
        &stats,
        memory_budget_chars,
    );

    // ---- 记忆层（L1/L2）：与在线管线同一份实现 ----
    let memory_wanted = wants(RecallLayer::L1) || wants(RecallLayer::L2);
    let raw_allowed = wants(RecallLayer::Raw) && policy.allow_raw_text;
    if wants(RecallLayer::Raw) && !policy.allow_raw_text {
        tracing::debug!("原文层被隐私策略关闭（allow_raw_text=false），本次不返回原文块");
    }
    // 嵌入 provider 取快照后在锁外使用（未配置 → 向量通道降级，检索走 BM25 + 关键词镜像）
    let embedding = engine.embedding_ref();
    let keyword_mirror = engine.keyword_mirror();
    // 人格类型按 persona 行显式解析（行缺失 / 读取失败 → None，共用召回内部保守降级）
    let persona_kind = super::resolve_persona_kind(engine.storage_ref().as_ref(), persona).await;
    let memory_output = assemble_recall_with(
        RecallInput {
            retriever: &retriever,
            keyword_mirror: &*keyword_mirror,
            storage: engine.storage_ref().as_ref(),
            embedding: embedding.as_deref(),
            query,
            persona_uid: Some(persona),
            persona_kind,
            retrieval: &retrieval,
            decay: &config.decay,
            utt: &utt,
            gates: RecallGates {
                memory_rag: memory_wanted,
                utt: raw_allowed,
            },
            // 摘要路子层开关：include 只含 l1 时记忆段与条目都不含 L2（反之亦然）
            memory_layers: RecallMemoryLayers {
                l1: wants(RecallLayer::L1),
                l2: wants(RecallLayer::L2),
            },
            now_ms: now_ms(),
            as_of_ms,
        },
        RecallOptions {
            trace,
            // 产品召回路径刷新访问时间（既有口径）；评测入口经 chat 侧另行传入。
            touch: true,
            ..RecallOptions::default()
        },
    )
    .await;

    // ---- 分层装配（顺序即注入优先级） ----
    let mut sections: Vec<String> = Vec::new();
    let mut items: Vec<RecallItem> = Vec::new();
    let mut truncated = false;

    // 1) 行为层（默认关闭；显式请求时渲染启用规则）
    if wants(RecallLayer::Behavior) {
        let (text, layer_items) = behavior_layer(engine, persona).await;
        push_section(&mut sections, &mut items, text, layer_items);
    }

    // 2) 知识层（判定器命中 + 时效召回；渲染走 memory 的卡片渲染）
    if wants(RecallLayer::Knowledge) {
        let (text, layer_items) = knowledge_layer(engine, persona, query, as_of_ms).await;
        push_section(&mut sections, &mut items, text, layer_items);
    }

    // 3) 表达层：自动风格规则（仅 Ready 状态注入）
    if wants(RecallLayer::Style) {
        let (text, layer_items) = style_layer(engine, persona).await;
        push_section(&mut sections, &mut items, text, layer_items);
    }

    // 4) 脉络层：近期 L1 摘要拼装跨会话叙事
    if wants(RecallLayer::Narrative) {
        let (text, layer_items) = narrative_layer(engine, persona).await;
        push_section(&mut sections, &mut items, text, layer_items);
    }

    // 5) 画像层（L3）：性格标签
    if wants(RecallLayer::L3) {
        let (text, layer_items) = trait_layer(engine, persona).await;
        push_section(&mut sections, &mut items, text, layer_items);
    }

    // 6) 记忆层：共用召回产出的上下文与结构化条目
    // 段落文本已由共用实现按 `memory_layers` 收窄（只请求 l1 时不含事件文本）；
    // 条目再按 include 逐层过滤，保证"未请求的分层不出现"。
    if memory_wanted {
        if let Some(text) = memory_output.memory_context.clone() {
            sections.push(text);
        }
        for hit in &memory_output.hits {
            if let Some(layer) = layer_from_hit(&hit.layer) {
                if wants(layer) {
                    items.push(RecallItem {
                        layer,
                        id: hit.id.clone(),
                        text: hit.text.clone(),
                        score: Some(hit.score),
                        time: iso_time(hit.created_at),
                    });
                }
            }
        }
    }

    // 7) 原文层（最高敏感层；策略允许时以文本段落返回，不进入结构化 items）
    if raw_allowed {
        if let Some(text) = memory_output.utt_context.clone() {
            sections.push(text);
        }
    }

    // ---- 预算裁剪 ----
    let mut context = sections.join("\n\n");
    if context.chars().count() > max_chars {
        context = truncate_chars(&context, max_chars);
        truncated = true;
        tracing::debug!(max_chars, "召回上下文超预算，已按字符边界截断");
    }
    if items.len() > max_items {
        items.truncate(max_items);
        truncated = true;
        tracing::debug!(max_items, "召回条目超上限，已截断");
    }

    let stats = RecallStats {
        mode: RecallMode::Search,
        channels: memory_output.channels.as_map(),
        truncated,
    };
    tracing::info!(
        persona = %persona,
        items = items.len(),
        context_chars = context.chars().count(),
        fused = memory_output.fused_count,
        filtered = memory_output.filtered_count,
        truncated,
        "召回用例完成（检索模式）"
    );

    Ok(RecallResult {
        context,
        items,
        stats,
    })
}

// =========================================================
// 辅助
// =========================================================

/// 检索命中分层字符串 → 召回分层枚举。
fn layer_from_hit(layer: &str) -> Option<RecallLayer> {
    match layer {
        "l1" => Some(RecallLayer::L1),
        "l2" => Some(RecallLayer::L2),
        _ => None,
    }
}

/// 按字符边界截断文本（超出部分丢弃，保证 UTF-8 完整）。
pub(super) fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// 把非空分层文本与条目并入装配结果。
fn push_section(
    sections: &mut Vec<String>,
    items: &mut Vec<RecallItem>,
    text: Option<String>,
    layer_items: Vec<RecallItem>,
) {
    if let Some(text) = text.filter(|t| !t.trim().is_empty()) {
        sections.push(text);
    }
    items.extend(layer_items);
}
