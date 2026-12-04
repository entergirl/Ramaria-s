//! crates/ramaria-memory/src/recall/assemble.rs - 召回装配实现（在线管线与服务层同源）
//!
//! 设计特点:
//! - 单份实现：检索（通道内 persona 隔离）→ 子层过滤 → 衰减重排 → share 阈值过滤
//!   → 段落与 utt 渲染
//! - 锁纪律：std 读锁只覆盖同步内存检索；embedding 生成与 touch_l1 在锁外 await，
//!   touch 可按装配选项关闭（评测口径）
//! - 静默降级：嵌入 / 镜像 / 索引任一缺席都返回结构完整的空输出
//! - 关向量零调用：`[retrieval].enable_vector = false` 时不生成任何查询 / 词条嵌入，
//!   utt 向量通道随 `query_vec = None` 退化为 BM25 子串口径
//! - 轨迹可选：`assemble_recall_with` 按阶段写入 `RecallTrace`，默认入口不构造轨迹

use std::sync::Arc;

use ramaria_core::types::{PersonaKind, now_ms};
use uuid::Uuid;

use crate::bm25::DocId;
use crate::decay::{DecayConfig, calc_retention};
use crate::keyword::CompositeIndex;
use crate::keyword::service::{KeywordPoolSnapshot, query_text_labels};
use crate::rag::{RagConfig, apply_layer_quotas, filter_by_persona, format_context_text};
use crate::retriever::{SearchRequest, SearchResult, UttHit, persona_amplified_top_k};
use crate::token_budget::estimate_tokens;
use crate::trace::{
    BudgetTrace, ChannelCandidate, DropReason, DroppedTrace, FusedEntryTrace, RetrievalTrace,
    UttTrace,
};
use crate::utils::EMBED_CALL_TIMEOUT;

use super::types::{
    KeywordMirrorSource, RecallChannels, RecallHit, RecallInput, RecallOptions, RecallOutput,
    RetrieverSource,
};

// =========================================================
// 共用召回装配
// =========================================================

/// 执行一次完整召回装配（不采集诊断轨迹）。
///
/// 参数:
/// - `input`: 召回输入（依赖句柄 + 生效配置 + 闸门 + 时间基准）。
///
/// 返回:
/// - 召回输出；任何降级路径都返回结构完整的输出而非错误（调用方按空值处理）。
///
/// 说明:
/// - 产品路径的默认入口：等价于 `assemble_recall_with(input, RecallOptions::default())`，
///   装配过程不构造任何轨迹数据。
pub async fn assemble_recall<R: RetrieverSource + ?Sized, K: KeywordMirrorSource + ?Sized>(
    input: RecallInput<'_, R, K>,
) -> RecallOutput {
    assemble_recall_with(input, RecallOptions::default()).await
}

/// 执行一次完整召回装配，并按需采集诊断轨迹。
///
/// 流程:
/// 1. 闸门判定：两个通道全关 → 直接返回空输出（不生成向量、不检索）；
/// 2. 查询向量：向量通道开启且（RAG 或白名单内 utt）需要时生成，失败降级为 None；
/// 3. 关键词镜像预取：锁内取快照 → 锁外异步查询 → 纯 `(label, score)` 交检索融合；
/// 4. 多通道检索（读锁内同步）：BM25 + 向量 + 图谱 + 关键词镜像，RRF 融合；
/// 5. 记忆子层过滤：按 `memory_layers` 剔除未请求的 L1 / L2 文档（图谱实体跟随 `l2`；两层全开 = 无操作）；
/// 6. 时间衰减（含访问加成）→ 按 `options.touch` 决定是否 touch_l1 刷新访问时间 → 按衰减后分数重排；
/// 7. share 阈值过滤（阈值取显式载体 `persona_kind`；人格隔离已在通道内完成）
///    → 分层条数配额（L1 / L2 各自上限，图谱放行）→ 段落渲染（`[相关记忆]`）→ 覆盖集合记录；
/// 8. utt 原文检索与预算渲染（白名单内且闸门开启）。
///
/// 参数:
/// - `input`: 召回输入（依赖句柄 + 生效配置 + 闸门 + 时间基准）；
/// - `options`: 装配选项；`trace` 为 `Some` 时按阶段写入轨迹，为 `None` 时与 `assemble_recall` 等价；
///   `touch` 为 `false` 时不刷新命中 L1 的访问时间（不写库、不改动本次排序与分数）；
///   `utt_chunk_chars` 为 `Some(n)` 时原文片段按固定 `n` 字符切块，`None` 保持整块语义。
///
/// 返回:
/// - 召回输出；任何降级路径都返回结构完整的输出而非错误（调用方按空值处理）。
///
/// 说明:
/// - 本函数是在线管线与服务层 recall 的唯一召回实现，行为等价由两入口共用同一份代码保证；
/// - 轨迹写入不改变任何计算、顺序与返回值：同一输入开 / 关轨迹得到逐字段相等的输出；
/// - 轨迹只记 label、分数与字符数，不含查询文本与记忆原文。
pub async fn assemble_recall_with<R: RetrieverSource + ?Sized, K: KeywordMirrorSource + ?Sized>(
    input: RecallInput<'_, R, K>,
    options: RecallOptions<'_>,
) -> RecallOutput {
    let RecallOptions {
        mut trace,
        touch,
        utt_chunk_chars,
    } = options;
    let mut output = RecallOutput::default();

    // 查询时钟：评测传 as_of 时同时作为衰减基准与未来过滤线；产品路径回退到 now_ms。
    let clock = input.as_of_ms.unwrap_or(input.now_ms);
    let as_of_ms = input.as_of_ms;

    // ---- 0. 轨迹：查询长度与本次生效的条数预算 ----
    // 条数上限与是否有命中无关，先写入，避免空召回时被读成"预算为零"。
    let rag_config = RagConfig::from_retrieval_config(input.retrieval);
    if let Some(t) = trace.as_deref_mut() {
        t.query_chars = input.query.chars().count();
        t.budget.max_memories = rag_config.max_memories;
    }

    // ---- 1. 闸门判定：两通道全关时直接返回（不生成向量、不检索） ----
    if !input.gates.memory_rag && !input.gates.utt {
        tracing::debug!("召回闸门全关，跳过检索装配");
        return output;
    }

    // utt 是否对本 persona 生效（原文白名单双闸门：开关 + 人格类型；类型取显式载体）。
    // 查询向量仅在向量通道开启且（RAG 或 utt 白名单内）需要时生成，避免无效 embedding 调用；
    // 关向量时本次召回不产生任何嵌入调用（utt 通道随之下沉到 BM25 子串口径）。
    let vector_enabled = input.retrieval.enable_vector;
    let utt_persona_allowed = input.gates.utt
        && input
            .persona_kind
            .is_some_and(|kind| input.utt.persona_kind_whitelist.contains(&kind));
    let need_query_vec = vector_enabled && (input.gates.memory_rag || utt_persona_allowed);

    // ---- 2. 查询向量（锁外 await；失败降级为 None） ----
    let query_vec: Option<Vec<f32>> = if !need_query_vec {
        tracing::debug!("无需查询向量，仅执行无需向量的通道");
        None
    } else {
        match input.embedding {
            Some(provider) if provider.is_available() => {
                match tokio::time::timeout(EMBED_CALL_TIMEOUT, provider.embed(input.query)).await {
                    Ok(Ok(vec)) => {
                        tracing::debug!(dim = vec.len(), "查询向量已生成");
                        Some(vec)
                    }
                    Ok(Err(e)) => {
                        tracing::warn!(%e, "查询向量生成失败，向量通道降级");
                        None
                    }
                    Err(_) => {
                        tracing::warn!(
                            timeout_ms = EMBED_CALL_TIMEOUT.as_millis() as u64,
                            "查询向量生成超时，向量通道降级"
                        );
                        None
                    }
                }
            }
            Some(_) => {
                tracing::debug!("嵌入模型不可用，跳过向量通道");
                None
            }
            None => {
                tracing::debug!("嵌入模型未配置，跳过向量通道");
                None
            }
        }
    };

    // ---- 2.1 轨迹：查询向量维度（未生成时为 None） ----
    if let Some(t) = trace.as_deref_mut() {
        t.query_vector_dim = query_vec.as_ref().map(Vec::len);
    }

    // ---- 2.2 条数配额（服务层按预算估算；直接调用时 0 回退历史值） ----
    // 融合取两层配额之和，避免只取 L1 配额把 L2 候选挤掉；
    // 只开单层时取该层配额，保证候选量与最终注入量匹配。
    // persona 预过滤在通道内完成：目标人格存在时按索引内活跃人格数放大候选量
    //（硬上限 20），使目标人格候选不被其他人格挤占；无目标人格时按单人格处理。
    let active_personas = if input.persona_uid.is_some() {
        input.retriever.active_persona_count()
    } else {
        1
    };
    let l1_k = nonzero_top_k(input.retrieval.l1_retrieve_top_k as usize, 4);
    let l2_k = nonzero_top_k(input.retrieval.l2_retrieve_top_k as usize, 2);
    let base_search_top_k = match (input.memory_layers.l1, input.memory_layers.l2) {
        (true, true) => l1_k + l2_k,
        (true, false) => l1_k,
        (false, true) => l2_k,
        (false, false) => 0,
    }
    .max(1);
    let search_top_k = persona_amplified_top_k(base_search_top_k, active_personas);
    let utt_top_k = nonzero_top_k(input.utt.retrieve_top_k as usize, 3);

    // ---- 3. 关键词镜像通道预取（混合检索第四通道） ----
    // 镜像查询异步（语义层需 embedding），必须在检索器读锁之前完成；
    // 预取后仅把 (label, score) 纯数据交给同步 search（无句柄泄漏）。
    let mut keyword_hits: Option<Vec<(String, f64)>> = None;
    if input.gates.memory_rag && input.retrieval.enable_keyword_channel {
        let kw_top_k = search_top_k;
        let snapshot: Option<(Arc<CompositeIndex>, KeywordPoolSnapshot)> =
            input.keyword_mirror.with_keyword_mirror(|mirror| {
                mirror
                    .filter(|svc| svc.doc_count() > 0)
                    .map(|svc| (svc.composite_arc(), svc.pool_snapshot()))
            });
        match snapshot {
            Some((composite, pool)) => {
                // 关向量时语义层不生成嵌入（退化为词典 + 字面口径），保证零嵌入调用
                let hits = query_text_labels(
                    &composite,
                    &pool,
                    input.query,
                    input.persona_uid,
                    input.embedding.filter(|_| vector_enabled),
                    kw_top_k,
                )
                .await;
                if hits.is_empty() {
                    tracing::debug!("关键词镜像无命中，跳过关键词通道");
                } else {
                    tracing::debug!(hits = hits.len(), "关键词镜像通道命中");
                    keyword_hits = Some(hits);
                }
            }
            None => {
                tracing::debug!("关键词镜像无文档，跳过关键词通道");
            }
        }
    }

    // ---- 4. 多通道检索 + utt 检索（读锁内同步，无 await） ----
    let query_owned = input.query.to_string();
    let persona_owned = input.persona_uid.map(str::to_string);
    let rag_active = input.gates.memory_rag;
    let keyword_for_search = keyword_hits.clone();
    let query_vec_snapshot = query_vec.clone();
    // 轨迹以返回值形式带出：检索器回调只做同步内存读取，不把 &mut 带进闭包。
    let trace_retrieval = trace.is_some();

    let (mut results, utt_hits, retrieval_trace): (
        Vec<SearchResult>,
        Vec<UttHit>,
        Option<RetrievalTrace>,
    ) = input.retriever.with_retriever(|retriever| {
        let Some(retriever) = retriever else {
            tracing::debug!("检索索引未加载，本次召回为空（不视为故障）");
            return (Vec::new(), Vec::new(), None);
        };

        // 4.1 摘要路多通道检索（RAG 闸门关闭时不执行）
        let (results, retrieval_trace) = if rag_active {
            let request = SearchRequest {
                query: query_owned.clone(),
                persona_uid: persona_owned.clone(),
                top_k: search_top_k,
                filter_share: true,
            };
            if trace_retrieval {
                let (results, retrieval) = retriever.search_traced_at(
                    &request,
                    query_vec_snapshot.as_deref(),
                    keyword_for_search,
                    as_of_ms,
                );
                (results, Some(retrieval))
            } else {
                let results = retriever.search_with_keyword_hits_at(
                    &request,
                    query_vec_snapshot.as_deref(),
                    keyword_for_search,
                    as_of_ms,
                );
                (results, None)
            }
        } else {
            (Vec::new(), None)
        };

        // 4.2 utt 原文块检索（白名单内且闸门开启；严格按 persona 隔离）
        let utt_hits = if utt_persona_allowed {
            match persona_owned.as_deref() {
                Some(puid) => retriever.search_utt(
                    &query_owned,
                    query_vec_snapshot.as_deref(),
                    utt_top_k,
                    Some(puid),
                ),
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };

        (results, utt_hits, retrieval_trace)
    });

    // ---- 轨迹：检索阶段结果落地（含四通道候选、融合条目与融合截断） ----
    if let Some(t) = trace.as_deref_mut() {
        if let Some(retrieval) = retrieval_trace {
            t.retrieval = retrieval;
        }
    }

    // ---- 4.3 记忆子层过滤（L1 / L2 分层开关） ----
    // 只请求单一子层时，另一层既不进段落文本也不进结构化条目（服务层 include 语义）；
    // 图谱实体来源为 L2 事件，跟随 l2 开关，仅请求 L1 时同样被剔除；
    // 两层全开（在线管线默认）时整个分支跳过，零开销、行为不变。
    if !(input.memory_layers.l1 && input.memory_layers.l2) {
        let before = results.len();
        if let Some(t) = trace.as_deref_mut() {
            for r in &results {
                if !input.memory_layers.allows(&r.layer) {
                    t.dropped.push(DroppedTrace {
                        id: r.doc_id.to_string(),
                        reason: DropReason::LayerFiltered,
                        score: r.rrf_score,
                    });
                }
            }
        }
        results.retain(|r| input.memory_layers.allows(&r.layer));
        tracing::debug!(
            before,
            after = results.len(),
            l1 = input.memory_layers.l1,
            l2 = input.memory_layers.l2,
            "记忆子层过滤已应用（未请求的子层不参与段落与条目）"
        );
    }

    // ---- 5. 时间衰减（含访问加成）+ touch 刷新 + 重排 ----
    if !results.is_empty() {
        let decay_config_l1 = DecayConfig::from_core(input.decay, "l1");
        let decay_config_l2 = DecayConfig::from_core(input.decay, "l2");

        // 收集命中的 L1 文档 id（供后续 touch 接线刷新 last_accessed_at）
        let mut touched_l1_ids: Vec<Uuid> = Vec::new();

        // 轨迹：label → 融合条目下标（label 在融合结果内唯一，回填免逐条线性查找）
        let trace_index: Option<std::collections::HashMap<String, usize>> =
            trace.as_deref_mut().map(|t| {
                t.retrieval
                    .fused
                    .iter()
                    .enumerate()
                    .map(|(index, entry)| (entry.id.clone(), index))
                    .collect()
            });

        for r in &mut results {
            let decay_config = if r.layer == "l2" {
                &decay_config_l2
            } else {
                &decay_config_l1
            };

            // salience: L1 取文档真值；L2 / 图谱无该字段，按中性值 0.5 处理。
            let salience = r.salience.unwrap_or(0.5);
            // calc_retention = calc_decay_r + apply_access_boost：
            // 近期被访问的 L1（last_accessed_at 已由 touch 刷新）保留率保底，
            // 使"刚聊过的话题"在衰减排序中更易召回。
            let decay_factor = calc_retention(
                r.created_at,
                r.last_accessed_at,
                clock,
                salience,
                decay_config,
            );
            r.rrf_score *= decay_factor;

            // 轨迹：按 label 回填衰减因子与衰减后分（未命中融合条目时不写）
            if let Some(t) = trace.as_deref_mut() {
                if let Some(index) = trace_index
                    .as_ref()
                    .and_then(|map| map.get(&r.doc_id.to_string()).copied())
                {
                    t.retrieval.fused[index].decay_factor = decay_factor;
                    t.retrieval.fused[index].decayed_score = r.rrf_score;
                }
            }

            if r.layer == "l1" {
                if let DocId::L1(id) = r.doc_id {
                    touched_l1_ids.push(id);
                }
            }

            tracing::trace!(
                doc_id = %r.doc_id,
                layer = %r.layer,
                last_accessed = ?r.last_accessed_at,
                decay_factor = format!("{:.4}", decay_factor),
                rrf_adjusted = format!("{:.4}", r.rrf_score),
                "时间衰减已应用（含访问加成）"
            );
        }

        // ---- 5.1 touch 接线：检索命中更新 last_accessed_at ----
        // 异步更新不阻塞检索：失败仅 warn（本次降级为无访问加成），
        // 成功使近期被检索的 L1 在下次检索中获得保底保留率（recent_boost_floor）。
        // 评测口径关闭 touch：不写库，后续召回看到同一份访问时间（条件间可复现）。
        if touch && !touched_l1_ids.is_empty() {
            let ids_for_touch = touched_l1_ids;
            // 访问时间按查询时钟写入：评测时钟不应把访问时间写到未来。
            if let Err(e) = input.storage.touch_l1(&ids_for_touch, clock).await {
                tracing::warn!(
                    count = ids_for_touch.len(),
                    error = %e,
                    "L1 访问时间刷新失败（touch 降级，访问加成本次不生效）"
                );
            } else {
                tracing::debug!(
                    count = ids_for_touch.len(),
                    "L1 访问时间已刷新（touch 接线，激活 recent_boost_*）"
                );
            }
        }

        // 重新按「衰减后分 / 本层最大衰减后分」排序（层内归一；L2 与图谱同组）。
        // 归因指标：记录归一前后 hits 窗口内的 L1 条数（前 = 纯衰减分序）。
        let hit_window = rag_config.max_memories;
        let l1_before = if hit_window == 0 {
            0
        } else {
            let mut plain: Vec<&SearchResult> = results.iter().collect();
            plain.sort_by(|a, b| {
                b.rrf_score
                    .partial_cmp(&a.rrf_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            plain
                .iter()
                .take(hit_window)
                .filter(|r| r.layer == "l1")
                .count()
        };
        sort_results_by_layer_normalized(&mut results);
        let l1_after = results
            .iter()
            .take(hit_window)
            .filter(|r| r.layer == "l1")
            .count();
        tracing::debug!(
            l1_before,
            l1_after,
            "层内归一对 hits 中 L1 条数的影响（前 = 纯衰减分序，后 = 层内归一序）"
        );

        // 轨迹：融合条目按同一归一化键重排，使顺序与结果一致（稳定排序，分数不变）。
        if let Some(t) = trace.as_deref_mut() {
            sort_fused_by_layer_normalized(&mut t.retrieval.fused);
        }

        // ---- 5.2 通道命中计数（诊断；基于融合后结果） ----
        output.channels = RecallChannels {
            vector: results.iter().filter(|r| r.vector_score.is_some()).count(),
            bm25: results.iter().filter(|r| r.bm25_score.is_some()).count(),
            keyword: keyword_hits.as_ref().map(Vec::len).unwrap_or(0),
            graph: results.iter().filter(|r| r.graph_score.is_some()).count(),
        };
        output.fused_count = results.len();

        // ---- 5.3 share 阈值过滤 + 分层配额 + 段落渲染 ----
        // 人格隔离在检索通道内完成；此处只按 share 阈值过滤（阈值取显式载体 `persona_kind`，
        // 未知类型 None 保守按最严的 char 阈值）。
        let persona_kind = input.persona_kind.unwrap_or(PersonaKind::Char);
        let persona_filtered = filter_by_persona(&results, persona_kind, &rag_config);

        // 轨迹：人格阈值过滤（候选集 = 过滤后、分层配额前）
        if let Some(t) = trace.as_deref_mut() {
            for r in &results {
                if !persona_filtered.iter().any(|kept| kept.doc_id == r.doc_id) {
                    t.dropped.push(DroppedTrace {
                        id: r.doc_id.to_string(),
                        reason: DropReason::PersonaShare,
                        score: r.rrf_score,
                    });
                }
            }
        }

        // 分层配额：L1 / L2 各自上限，图谱与未知层放行（最终由总 cap 约束）；
        // 保持衰减后分数顺序，超配额条目记 `LayerQuota`。
        let (filtered, quota_dropped) = apply_layer_quotas(persona_filtered, l1_k, l2_k);
        output.filtered_count = filtered.len();
        if let Some(t) = trace.as_deref_mut() {
            for (id, score) in quota_dropped {
                t.dropped.push(DroppedTrace {
                    id,
                    reason: DropReason::LayerQuota,
                    score,
                });
            }
        }

        // 轨迹：条数预算（候选集 = 分层配额后的最终候选）
        if let Some(t) = trace.as_deref_mut() {
            let candidates = filtered.len();
            let max_memories = rag_config.max_memories;
            t.budget = BudgetTrace {
                max_memories,
                candidates,
                kept: candidates.min(max_memories),
                tokens_before: filtered
                    .iter()
                    .map(|r| estimate_tokens(&r.doc_summary))
                    .sum(),
                tokens_after: 0,
            };
            for r in filtered.iter().skip(max_memories) {
                t.dropped.push(DroppedTrace {
                    id: r.doc_id.to_string(),
                    reason: DropReason::MaxMemories,
                    score: r.rrf_score,
                });
            }
        }

        if filtered.is_empty() {
            tracing::debug!("share 阈值过滤后无结果");
        } else {
            let context = format_context_text(&filtered, &rag_config);

            // 记录"实际进入上下文文本"的文档标识（RAG 覆盖集合）。
            // 语义边界: 与 format_context_text 同批——只取过滤后、受
            // rag_max_memories 截断约束的文档（L1 uuid / L2 事件 id）；
            // 图谱实体无文档映射，不纳入覆盖集合。
            output.doc_labels = filtered
                .iter()
                .take(rag_config.max_memories)
                .filter(|r| matches!(&r.doc_id, DocId::L1(_) | DocId::L2(_)))
                .map(|r| r.doc_id.to_string())
                .collect();

            output.hits = filtered
                .iter()
                .take(rag_config.max_memories)
                .map(|r| RecallHit {
                    layer: r.layer.clone(),
                    id: r.doc_id.to_string(),
                    text: r.doc_summary.clone(),
                    score: r.rrf_score,
                    created_at: r.created_at,
                })
                .collect();

            tracing::debug!(
                total_results = results.len(),
                filtered = filtered.len(),
                context_chars = context.chars().count(),
                covered_labels = output.doc_labels.len(),
                "记忆上下文已组装（含时间衰减）"
            );

            output.memory_context = Some(context);
        }
    } else {
        tracing::debug!("无记忆上下文（utt 通道继续）");
    }

    // ---- 6. utt 原文片段渲染（预算裁剪在渲染内完成；整块或定长 chunk 两种口径）----
    // 轨迹：生效状态与命中候选先落地，渲染字符数在渲染后回填。
    if let Some(t) = trace.as_deref_mut() {
        t.utt = UttTrace {
            active: utt_persona_allowed,
            candidates: utt_hits
                .iter()
                .enumerate()
                .map(|(index, hit)| ChannelCandidate {
                    id: format!("L0:{}", hit.doc.id),
                    raw_score: hit.score,
                    rank: index + 1,
                })
                .collect(),
            rendered_chars: 0,
            budget_chars: input.utt.max_block_chars as usize,
        };
    }

    if !utt_hits.is_empty() {
        let budget_chars = input.utt.max_block_chars as usize;
        let rendered = match utt_chunk_chars {
            Some(chunk_chars) => {
                crate::prompt::builder::render_utt_chunks(&utt_hits, chunk_chars, budget_chars)
            }
            None => crate::prompt::builder::render_utt_context(&utt_hits, budget_chars),
        };
        if let Some(t) = trace.as_deref_mut() {
            t.utt.rendered_chars = rendered.chars().count();
        }
        if !rendered.is_empty() {
            tracing::debug!(
                persona_uid = input.persona_uid.unwrap_or("none"),
                hits = utt_hits.len(),
                budget_chars = input.utt.max_block_chars,
                "utt 原文片段已渲染（不记录内容）"
            );
            output.utt_context = Some(rendered);
        }
    } else if utt_persona_allowed {
        tracing::debug!("utt 原文块无命中，跳过注入");
    } else {
        tracing::debug!(
            utt_gate = input.gates.utt,
            persona_uid = input.persona_uid.unwrap_or("none"),
            "utt 通道未生效（闸门关闭或 persona 不在白名单），跳过原文注入"
        );
    }

    // ---- 7. 轨迹：最终上下文文本的估算 token（上下文为 None 时记 0） ----
    if let Some(t) = trace {
        t.budget.tokens_after = output
            .memory_context
            .as_deref()
            .map(estimate_tokens)
            .unwrap_or(0);
    }

    output
}

// =========================================================
// 辅助
// =========================================================

/// 按「衰减后分 / 本层最大衰减后分」降序排序（层内归一）。
///
/// 口径:
/// - `l1` 取 L1 组内最大衰减后分；`l2` 与图谱实体同组，取非 L1 组内最大值；
/// - 只改变排序键，`rrf_score` 仍为衰减后原值（展示与轨迹分数不受影响）；
/// - 稳定排序：归一后同值保持排序前的相对顺序。
pub(super) fn sort_results_by_layer_normalized(results: &mut [SearchResult]) {
    let (max_l1, max_l2) = layer_maxima(results.iter().map(|r| (r.layer.as_str(), r.rrf_score)));
    results.sort_by(|a, b| {
        let left = normalized_layer_score(a.layer.as_str(), a.rrf_score, max_l1, max_l2);
        let right = normalized_layer_score(b.layer.as_str(), b.rrf_score, max_l1, max_l2);
        right
            .partial_cmp(&left)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

/// 轨迹融合条目按同一层内归一键重排（分数不回填、不改动）。
fn sort_fused_by_layer_normalized(entries: &mut [FusedEntryTrace]) {
    let (max_l1, max_l2) =
        layer_maxima(entries.iter().map(|e| (e.layer.as_str(), e.decayed_score)));
    entries.sort_by(|a, b| {
        let left = normalized_layer_score(a.layer.as_str(), a.decayed_score, max_l1, max_l2);
        let right = normalized_layer_score(b.layer.as_str(), b.decayed_score, max_l1, max_l2);
        right
            .partial_cmp(&left)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

/// 统计 L1 与「L2 + 图谱」两组各自的最大分。
fn layer_maxima<'a>(scores: impl Iterator<Item = (&'a str, f64)>) -> (f64, f64) {
    let mut max_l1 = 0.0_f64;
    let mut max_l2 = 0.0_f64;
    for (layer, score) in scores {
        if layer == "l1" {
            max_l1 = max_l1.max(score);
        } else {
            max_l2 = max_l2.max(score);
        }
    }
    (max_l1, max_l2)
}

/// 层内归一后的排序键（组内最大分 <= 0 时记 0）。
fn normalized_layer_score(layer: &str, score: f64, max_l1: f64, max_l2: f64) -> f64 {
    let max = if layer == "l1" { max_l1 } else { max_l2 };
    if max > 0.0 { score / max } else { 0.0 }
}

/// 条数配额取值：配置为 0（未经服务层估算）时回退历史值。
fn nonzero_top_k(value: usize, fallback: usize) -> usize {
    if value > 0 { value } else { fallback }
}

/// 返回当前 Unix 毫秒时间（与内核 `now_ms` 同源，便于调用方构造输入）。
pub fn current_now_ms() -> i64 {
    now_ms()
}
