//! crates/ramaria-memory/src/inference/orchestrator/phase_b/run.rs - Phase B 推断编排主流程
//!
//! 设计特点:
//! - 加载旧 traits → 因果链/动机文本注入 → 三步推断 → 后处理 diff → 持久化。
//! - 首轮推断（无旧 traits）跳过 post_process diff 计算。
//! - 候选态条目参与 diff 匹配，更新时保留候选态，转正与降级由置信度下限收敛决定。
//! - LLM 推断失败时降级至 mock_infer，不阻塞主流程。
//! - 单条 trait 落库失败仅告警跳过，不影响其余 trait。
//! - Manual 来源 trait 落库防御：不被更新（不改写 source）也不被废弃（与 diff 层豁免双重保证）。

use ramaria_core::{
    RamariaResult,
    traits::{LlmProvider, StorageBackend},
    types::{
        PersonalityTrait, PersonalityTraitHistory, TraitHistoryAction, TraitSource, TraitStatus,
        now_ms,
    },
};
use tracing::{debug, error, info, warn};

use crate::inference::{
    causal::{
        extract_causal_features, extract_causal_features_extended, format_causal_features_text,
    },
    inferrer::{
        InferrerConfig, PostProcessResult, format_motive_stats, mock_infer, post_process_inference,
    },
    stats::{StatsSummary, match_category},
};

use super::super::types::{PhaseBResult, PhaseBSource};
use super::admit::admit_traits;
use super::three_step::run_three_step_inference;

// =========================================================
// Phase B: LLM 三步结构化推断编排
// =========================================================

/// 执行 Phase B 推断：三步 prompt → LLM → JSON 解析 → post_process → 写入 DB。
///
/// 流程:
/// 1. 从 DB 加载已有 trait 列表（用于后处理对比）。
/// 2. 构建 Step 1 prompt，调用 LLM 获取逐分类性格信号。
/// 3. 构建 Step 2 prompt，调用 LLM 进行跨分类一致性分析。
/// 4. 构建 Step 3 prompt，调用 LLM 合成结构化性格画像。
/// 5. 任一 LLM 步骤失败 → 降级至 mock_infer（基于统计规则推断）。
/// 6. 首轮推断（无旧 traits）跳过 post_process diff 计算。
/// 7. 将推断结果持久化到 personality_traits 表。
///
/// 参数:
/// - `llm`: LLM provider，用于三步推断。
/// - `storage`: 存储后端，用于读写 personality_traits。
/// - `stats`: Phase A 统计摘要。
/// - `persona_uid`: 目标人格标识。
/// - `config`: 推断器配置。
/// - `causal_extended_enabled`: 是否注入 A8 扩展特征（时延分布 + 情绪沿链走势）。
///   `false` → 回退 v1.7 仅注入链长/循环模式（文本逐字节等价）。
///
/// 返回:
/// - PhaseBResult：包含保存/更新/废弃的 trait 数量及推断来源。
pub async fn run_phase_b_inference(
    llm: &dyn LlmProvider,
    storage: &dyn StorageBackend,
    stats: &StatsSummary,
    persona_uid: &str,
    config: &InferrerConfig,
    causal_extended_enabled: bool,
) -> RamariaResult<PhaseBResult> {
    let persona_owned = persona_uid.to_string();

    // ---- 1. 加载已有 traits ----
    // 候选条目参与 diff：同标签的新推断改写既有候选行，不新增重复行；
    // 废弃 / 历史条目不参与（不复活、不二次废弃）。
    let old_traits: Vec<PersonalityTrait> = storage
        .list_traits_by_persona_all_statuses(&persona_owned)
        .await
        .map_err(|e| {
            error!(persona_uid = %persona_owned, error = %e, "Phase B: 加载已有 traits 失败");
            e
        })?
        .into_iter()
        .filter(|t| matches!(t.status, TraitStatus::Active | TraitStatus::Candidate))
        .collect();

    let is_first_round = old_traits.is_empty();
    if is_first_round {
        info!(persona_uid = %persona_owned, "Phase B: 首轮推断，跳过 post_process diff 和 drift_detection");
    } else {
        info!(
            persona_uid = %persona_owned,
            old_trait_count = old_traits.len(),
            "Phase B: 加载已有 traits，执行增量推断"
        );
    }

    // ---- 1.5. 因果链特征提取（A8） ----
    let causal_text = match storage
        .list_event_relations_by_persona(&persona_owned)
        .await
    {
        Ok(relations) if !relations.is_empty() => {
            // 查询该 persona 的所有事件用于类别映射
            let events = storage
                .list_events_by_persona(&persona_owned, 0, 10000)
                .await
                .unwrap_or_default();
            // 独立开关：开启时补齐时延分布 + 情绪沿链走势扩展段；
            // 关闭时回退 v1.7 路径（仅链长/循环模式），文本逐字节等价。
            let features = if causal_extended_enabled {
                extract_causal_features_extended(&events, &relations)
            } else {
                extract_causal_features(&events, &relations)
            };
            let text = format_causal_features_text(&features);
            if !text.is_empty() {
                debug!(
                    persona_uid = %persona_owned,
                    chain_length = features.chain_length,
                    cycle_count = features.cyclic_patterns.len(),
                    latency_sampled = features.latency_stats.sampled_edge_count,
                    emotion_sampled = features.emotion_trend.sampled_node_count,
                    "Phase B: 因果链特征提取完成"
                );
            }
            text
        }
        Ok(_) => {
            debug!(persona_uid = %persona_owned, "Phase B: 无事件关系数据，跳过因果链分析");
            String::new()
        }
        Err(e) => {
            warn!(persona_uid = %persona_owned, error = %e, "Phase B: 查询事件关系失败，跳过因果链分析");
            String::new()
        }
    };

    // ---- 1.6. 动机维度统计文本（E 模块） ----
    let motive_stats_text = if !stats.motive_stats.is_empty() {
        let text = format_motive_stats(&stats.motive_stats, 5);
        if !text.is_empty() {
            debug!(
                persona_uid = %persona_owned,
                motive_count = stats.motive_stats.len(),
                "Phase B: 动机维度统计已格式化"
            );
        }
        text
    } else {
        debug!(persona_uid = %persona_owned, "Phase B: 无动机数据，跳过动机维度统计");
        String::new()
    };

    // ---- 2. 三步 LLM 推断（含降级） ----
    let causal_text_ref: Option<&str> = if causal_text.is_empty() {
        None
    } else {
        Some(&causal_text)
    };
    let motive_stats_ref: Option<&str> = if motive_stats_text.is_empty() {
        None
    } else {
        Some(&motive_stats_text)
    };
    let inference_result = run_three_step_inference(
        llm,
        stats,
        persona_uid,
        config,
        causal_text_ref,
        motive_stats_ref,
    )
    .await;

    let (mut result, source) = match inference_result {
        Ok(r) => {
            info!(persona_uid = %persona_owned, trait_count = r.traits.len(), "Phase B: LLM 三步推断完成");
            (r, PhaseBSource::LlmInference)
        }
        Err(e) => {
            warn!(persona_uid = %persona_owned, error = %e, "Phase B: LLM 推断失败，降级至 mock_infer");
            (
                mock_infer(stats, &persona_owned),
                PhaseBSource::MockFallback,
            )
        }
    };

    // ---- 2.5. 分层准入校验（首轮与增量共用） ----
    let (admitted_traits, layer_admission) = admit_traits(result.traits, &stats.layer_admission);
    result.traits = admitted_traits;
    let dropped_labels: Vec<&str> = layer_admission
        .dropped
        .iter()
        .map(|(label, _)| label.as_str())
        .collect();
    info!(
        persona_uid = %persona_owned,
        base = layer_admission.per_layer.base.admitted,
        primary = layer_admission.per_layer.primary.admitted,
        accent = layer_admission.per_layer.accent.admitted,
        dropped = layer_admission.dropped.len(),
        promoted = layer_admission.promoted.len(),
        dropped_labels = ?dropped_labels,
        "Phase B: 分层准入完成"
    );

    // ---- 3. 后处理：与旧 traits 对比 ----
    let post_result = if is_first_round {
        // 首轮推断：所有 trait 直接新增，不做 diff
        info!(persona_uid = %persona_owned, "Phase B: 首轮推断，所有 trait 直接新增");
        PostProcessResult {
            to_add: result.traits.clone(),
            to_update: vec![],
            to_deprecate: vec![],
            diffs: vec![],
        }
    } else {
        post_process_inference(&result, &old_traits, &persona_owned, &stats.categories)
    };

    // ---- 4. 持久化 ----
    let mut traits_saved = 0usize;
    let mut traits_updated = 0usize;
    let mut traits_deprecated = 0usize;
    let mut active_trait_ids: Vec<i64> = Vec::new();

    // 已有 trait 的 ID 列表（用于 Phase C）
    // 先收集未废弃的旧 trait ID
    for t in &old_traits {
        if t.status == TraitStatus::Active {
            active_trait_ids.push(t.id);
        }
    }

    // Manual 豁免集合（落库层防御：即使 diff 口径变化，Manual 的 source 与状态也不被改写）
    let manual_ids: std::collections::HashSet<i64> = old_traits
        .iter()
        .filter(|t| t.status == TraitStatus::Active && t.source == TraitSource::Manual)
        .map(|t| t.id)
        .collect();

    // 旧 trait 快照：更新与废弃写历史时取旧证据量 / 置信度
    let old_by_id: std::collections::HashMap<i64, &PersonalityTrait> =
        old_traits.iter().map(|t| (t.id, t)).collect();

    // 4a. 新增 trait
    for mut t in post_result.to_add {
        t.persona_uid = persona_owned.clone();
        t.source = TraitSource::Inferred;
        // 新条目先按生效落库；置信度下限收敛会在 Phase C 后统一调整状态。
        t.status = TraitStatus::Active;
        // 首轮推断置信度初始值
        if t.confidence == 0.0 {
            t.confidence = 0.5;
        }
        if t.evidence == 0.0 {
            t.evidence = 1.0;
        }
        if t.consistency == 0.0 {
            t.consistency = 0.5;
        }

        match storage.save_trait(&t).await {
            Ok(id) => {
                traits_saved += 1;
                active_trait_ids.push(id);
                record_trait_history(
                    storage,
                    PersonalityTraitHistory {
                        id: 0,
                        persona_uid: persona_owned.clone(),
                        trait_id: id,
                        action: TraitHistoryAction::Add,
                        layer: t.layer,
                        category: history_category(stats, &t.trait_label),
                        trait_label: t.trait_label.clone(),
                        status: t.status,
                        confidence: t.confidence,
                        evidence_delta: t.evidence,
                        created_at: now_ms(),
                    },
                )
                .await;
                debug!(
                    persona_uid = %persona_owned,
                    trait_label = %t.trait_label,
                    trait_id = id,
                    "Phase B: 新增 trait 已保存"
                );
            }
            Err(e) => {
                warn!(
                    persona_uid = %persona_owned,
                    trait_label = %t.trait_label,
                    error = %e,
                    "Phase B: 新增 trait 保存失败（跳过，不影响其他 trait）"
                );
            }
        }
    }

    // 4b. 更新已有 trait
    // `to_update` 元素为 (old_id: i64, updated_trait: PersonalityTrait)
    for (old_id, mut updated_trait) in post_result.to_update {
        if manual_ids.contains(&old_id) {
            debug!(
                persona_uid = %persona_owned,
                old_id,
                "Phase B: Manual trait 豁免更新（跳过）"
            );
            continue;
        }
        updated_trait.id = old_id;
        updated_trait.persona_uid = persona_owned.clone();
        updated_trait.source = TraitSource::Inferred;

        let old = old_by_id.get(&old_id).copied();
        // 保留旧条目的候选态：更新不得把低置信度条目悄悄转正；
        // 生效条目更新后仍为生效，最终状态由置信度下限收敛决定。
        updated_trait.status = match old {
            Some(row) if row.status == TraitStatus::Candidate => TraitStatus::Candidate,
            _ => TraitStatus::Active,
        };

        match storage.save_trait(&updated_trait).await {
            Ok(saved_id) => {
                traits_updated += 1;
                if !active_trait_ids.contains(&old_id) {
                    active_trait_ids.push(old_id);
                }
                record_trait_history(
                    storage,
                    PersonalityTraitHistory {
                        id: 0,
                        persona_uid: persona_owned.clone(),
                        trait_id: saved_id,
                        action: TraitHistoryAction::Update,
                        layer: updated_trait.layer,
                        category: history_category(stats, &updated_trait.trait_label),
                        trait_label: updated_trait.trait_label.clone(),
                        status: updated_trait.status,
                        confidence: updated_trait.confidence,
                        evidence_delta: updated_trait.evidence
                            - old.map(|trait_row| trait_row.evidence).unwrap_or(0.0),
                        created_at: now_ms(),
                    },
                )
                .await;
                debug!(
                    persona_uid = %persona_owned,
                    trait_label = %updated_trait.trait_label,
                    old_id,
                    "Phase B: 更新 trait 已保存"
                );
            }
            Err(e) => {
                warn!(
                    persona_uid = %persona_owned,
                    trait_label = %updated_trait.trait_label,
                    error = %e,
                    "Phase B: 更新 trait 保存失败（跳过）"
                );
            }
        }
    }

    // 4c. 废弃旧 trait（`to_deprecate` 为旧 trait ID 列表）
    for old_id in post_result.to_deprecate {
        if manual_ids.contains(&old_id) {
            debug!(
                persona_uid = %persona_owned,
                old_id,
                "Phase B: Manual trait 豁免废弃（跳过）"
            );
            continue;
        }
        let old = old_by_id.get(&old_id).copied();
        match storage
            .update_trait_status(old_id, TraitStatus::Deprecated)
            .await
        {
            Ok(_) => {
                traits_deprecated += 1;
                active_trait_ids.retain(|&id| id != old_id);
                if let Some(old) = old {
                    record_trait_history(
                        storage,
                        PersonalityTraitHistory {
                            id: 0,
                            persona_uid: persona_owned.clone(),
                            trait_id: old_id,
                            action: TraitHistoryAction::Deprecate,
                            layer: old.layer,
                            category: history_category(stats, &old.trait_label),
                            trait_label: old.trait_label.clone(),
                            status: TraitStatus::Deprecated,
                            confidence: old.confidence,
                            evidence_delta: 0.0,
                            created_at: now_ms(),
                        },
                    )
                    .await;
                }
                debug!(
                    persona_uid = %persona_owned,
                    old_id,
                    "Phase B: trait 已标记废弃"
                );
            }
            Err(e) => {
                warn!(
                    persona_uid = %persona_owned,
                    old_id,
                    error = %e,
                    "Phase B: 废弃 trait 状态更新失败（跳过）"
                );
            }
        }
    }

    info!(
        persona_uid = %persona_owned,
        saved = traits_saved,
        updated = traits_updated,
        deprecated = traits_deprecated,
        source = ?source,
        "Phase B: 推断完成并持久化"
    );

    Ok(PhaseBResult {
        traits_saved,
        traits_updated,
        traits_deprecated,
        source,
        trait_ids: active_trait_ids,
        traits: result.traits,
        layer_admission,
    })
}

// =========================================================
// 画像历史
// =========================================================

/// 按标签前缀匹配 Phase A 统计的领域分类（与 trait 转换阶段的分类口径一致）。
///
/// 返回:
/// - 命中的分类名；无命中返回 `None`（历史行 category 留空）。
fn history_category(stats: &StatsSummary, label: &str) -> Option<String> {
    match_category(&stats.categories, label).map(str::to_string)
}

/// 追加一条画像历史；失败只告警，不阻塞画像落库。
async fn record_trait_history(storage: &dyn StorageBackend, entry: PersonalityTraitHistory) {
    if let Err(error) = storage.append_trait_history(&entry).await {
        warn!(
            persona_uid = %entry.persona_uid,
            trait_id = entry.trait_id,
            action = entry.action.as_str(),
            error = %error,
            "Phase B: 画像历史写入失败（跳过）"
        );
    }
}
