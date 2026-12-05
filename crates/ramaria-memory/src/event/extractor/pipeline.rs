//! crates/ramaria-memory/src/event/extractor/pipeline.rs - L1→L2 事件提取主流程
//!
//! 设计特点:
//! - 触发门禁 → 未吸收 L1 语义聚类 → 逐簇两阶段提取（候选枚举 → 字段展开）
//! - 候选枚举不设数量上限，代码按来源数/置信度排序后以 `max_events` 截断
//! - 展开缺失或失败时用候选骨架合成事件，不整簇丢弃；候选阶段失败才降级
//! - 失败降级为低置信混合事件，全流程收集后单事务写入
//! - 写入前自动生成 paraphrase，任一步失败整体回滚

use super::*;

impl<'a> EventExtractor<'a> {
    // =========================================================
    // 公共 API
    // =========================================================

    /// 为指定人格提取事件。
    ///
    /// 流程:
    /// 1. 检查触发条件
    /// 2. 如果不满足触发条件，静默返回空 Vec
    /// 3. 读取未吸收 L1 并通过 TopicBatcher 语义聚类
    /// 4. 对每个簇两阶段调用 LLM：
    ///    - 候选枚举（不注入补充上下文，不设数量上限）；
    ///    - 代码选择（校验/去重/排序/截断）；
    ///    - 字段展开（逐条展开 11 字段与关系）。
    ///
    ///    候选阶段失败/无候选时降级为低置信混合事件；展开失败时用候选骨架合成事件。
    /// 5. 解析 JSON → 构建 MemoryEvent 列表（含 paraphrase 生成与相似度去重）
    /// 6. 收集事件 + 来源链接 + 事件关系 + 待吸收 L1
    /// 7. 单事务写入批次（事件 + 来源 + 关系 + L1 吸收标记）
    ///
    /// 注意:
    /// - `event_relations` 映射见 `map_cluster_relations`（6 种关系类型）。
    ///   映射条件：展开结果事件数与选中候选数一致，且本簇已保存事件数 ≥ 2；
    ///   索引越界/端点被相似度去重跳过/自引用均丢弃，不错误连边。
    /// - 批次写入为全事务语义（`StorageBackend::save_event_batch`）：
    ///   任一环节失败整体回滚并上抛，上层重试不会产生半批数据。
    ///
    /// 参数:
    /// - `persona_uid`: 分析对象的人格标识。传空字符串表示分析默认用户。
    ///
    /// 返回:
    /// - 成功时返回提取的事件列表（可能为空；事件 id 已回填）。
    /// - 批次写入失败时整体回滚并返回错误（上层应重试或降级）。
    pub async fn extract_events(&mut self, persona_uid: &str) -> RamariaResult<Vec<MemoryEvent>> {
        // 1. 检查触发条件
        if !self.should_trigger(persona_uid).await? {
            debug!(%persona_uid, "未满足事件提取触发条件，跳过");
            return Ok(vec![]);
        }

        // 2. 读取未吸收 L1
        let l1_list = self
            .storage
            .list_unabsorbed_l1(persona_uid)
            .await
            .map_err(|e| {
                warn!(%persona_uid, error=%e, "读取未吸收 L1 失败");
                RamariaError::storage(format!("读取 {persona_uid} 未吸收 L1 失败: {e}"))
            })?;

        if l1_list.is_empty() {
            debug!(%persona_uid, "无未吸收 L1");
            return Ok(vec![]);
        }

        // 2.5 L2 聚类去重指纹检查（v1.5 三层生成缓存 C）
        //
        // 语义: 若同一 L1 集合此前已被聚类且无任何事件产出（已登记指纹），
        // 则本次直接跳过——重跑/重试/失败恢复场景不重复聚类、不重复花费 API 账单。
        // 集合一旦变化（新增/移除 L1），指纹必然变化，自动触发重新聚类。
        //
        // 降级: 指纹查询失败仅记 warn 并继续正常聚类（不阻塞主流程）。
        let fingerprint = compute_l1_set_fingerprint(&l1_list);
        let fingerprint_enabled = self.config.l2_fingerprint_enabled;
        if fingerprint_enabled {
            match self
                .storage
                .l2_fingerprint_exists(persona_uid, &fingerprint)
                .await
            {
                Ok(true) => {
                    info!(
                        %persona_uid,
                        fingerprint = %fingerprint,
                        l1_count = l1_list.len(),
                        "L2 集合指纹命中：同集合已聚类且无产出，跳过本次事件提取（不重复聚类）"
                    );
                    return Ok(vec![]);
                }
                Ok(false) => {
                    debug!(
                        %persona_uid,
                        fingerprint = %fingerprint,
                        l1_count = l1_list.len(),
                        "L2 集合指纹未命中，正常聚类"
                    );
                }
                Err(e) => {
                    warn!(
                        %persona_uid,
                        fingerprint = %fingerprint,
                        error = %e,
                        "L2 集合指纹查询失败，降级正常聚类（不阻塞）"
                    );
                }
            }
        }

        // 3. 转换为 L1Item 并通过 TopicBatcher 语义聚类
        let l1_items: Vec<L1Item> = l1_list.iter().map(L1Item::from).collect();
        let now = now_ms();
        let (clusters, _expired) = self.batcher.build_clusters(l1_items, now);

        if clusters.is_empty() {
            debug!(%persona_uid, "TopicBatcher 未产出簇，跳过事件提取");
            // 无产出也登记指纹：下次同集合直接跳过（不重复聚类）
            self.record_fingerprint_if_no_output(persona_uid, &fingerprint, 0)
                .await;
            return Ok(vec![]);
        }

        // 查询 persona 显示名称，用于 Prompt 中替换"用户"
        let persona_name = self
            .storage
            .get_persona_by_uid(persona_uid)
            .await
            .map(|p| p.map(|p| p.name).unwrap_or_else(|| persona_uid.to_string()))
            .unwrap_or_else(|e| {
                warn!(%persona_uid, error = %e, "查询 persona 名称失败，回退到 uid");
                persona_uid.to_string()
            });

        info!(
            %persona_uid,
            total_l1 = l1_list.len(),
            cluster_count = clusters.len(),
            "TopicBatcher 聚类完成"
        );

        // 4. 对每个簇独立调用 LLM 两阶段提取事件。
        // 循环内只累积，不写库；循环结束后以单事务写入批次（失败整体回滚）。
        // 下标约定: sources / relations 的下标均指向 batch.events 位置。
        let mut batch = EventBatchWrite::default();
        let mut all_l1_ids: Vec<Uuid> = Vec::new();

        // 4.0 相似度去重事件池（v1.5）：取 persona 最近 N 条已有事件，
        // 供新提取事件做近似重复比对（重跑场景不产生重复事件）。
        // 降级: 查询失败记 warn 后置空池（跳过相似度去重，不阻塞提取）。
        let dedup_pool = if fingerprint_enabled {
            match self
                .storage
                .list_recent_events(persona_uid, self.config.l2_recent_events_limit)
                .await
            {
                Ok(pool) => pool,
                Err(e) => {
                    warn!(
                        %persona_uid,
                        error = %e,
                        "相似度去重：查询最近事件失败，本次跳过相似度去重（不阻塞）"
                    );
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        let mut dedup_skipped = 0usize;
        // 候选轨迹计数（只在内存与日志，不写库、不加列）
        let mut candidate_total = 0usize;
        let mut selected_total = 0usize;
        let mut dropped_invalid_total = 0usize;
        let mut dropped_duplicate_total = 0usize;
        let mut dropped_cap_total = 0usize;
        let mut expansion_fallback_total = 0usize;

        for (ci, cluster) in clusters.iter().enumerate() {
            let cluster_l1_ids: Vec<Uuid> = cluster.l1_items.iter().map(|i| i.id).collect();
            let cluster_size = cluster.l1_items.len();

            // 找到对应的原始 MemoryL1（用于降级和 event_sources）
            let cluster_l1: Vec<&MemoryL1> = cluster_l1_ids
                .iter()
                .filter_map(|id| l1_list.iter().find(|l| l.id == *id))
                .collect();

            // 格式化簇内 L1
            let formatted = Self::format_l1_from_cluster(cluster);

            // CompositeIndex 补充上下文检索（只用于展开阶段，不进入候选枚举）
            let context_docs = if let Some(retriever) = self.retriever {
                let ctx_retriever =
                    ContextRetriever::new(retriever, self.config.context_retriever.clone());
                ctx_retriever.retrieve_context(cluster, persona_uid)
            } else {
                Vec::new()
            };

            let other_name = self.config.other_persona_name.as_deref();

            // ===== 阶段 1：候选枚举（召回，不注入补充上下文）=====
            let candidate_prompt =
                build_event_candidate_prompt_for_persona(&formatted, &persona_name, other_name);
            let candidate_request = self.build_request(candidate_prompt);
            let raw_candidates = match self.llm.chat(&candidate_request).await {
                Ok(text) => text,
                Err(e) => {
                    warn!(%persona_uid, cluster_idx = ci, error=%e,
                        "簇 {} 候选枚举调用失败，触发降级", ci);
                    self.push_degraded_cluster(
                        persona_uid,
                        &cluster_l1,
                        &cluster_l1_ids,
                        &mut batch,
                        &mut all_l1_ids,
                    );
                    continue;
                }
            };
            // 隐私红线：LLM 原始响应不落日志，仅记录字符长度供诊断
            debug!(%persona_uid, cluster_idx = ci,
                len = raw_candidates.chars().count(),
                "候选枚举返回 {} 字符（原始响应不记录）", raw_candidates.chars().count());

            let candidates = match Self::parse_candidate_response(&raw_candidates) {
                Ok(list) => list,
                Err(_) => {
                    warn!(%persona_uid, cluster_idx = ci, "簇 {} 候选枚举解析失败，触发降级", ci);
                    self.push_degraded_cluster(
                        persona_uid,
                        &cluster_l1,
                        &cluster_l1_ids,
                        &mut batch,
                        &mut all_l1_ids,
                    );
                    continue;
                }
            };

            // 代码选择：校验来源、去重、排序、按上限截断（不设置信度门槛）
            let selection = select_candidates(candidates, cluster_size, self.config.max_events);
            if selection.selected.is_empty() {
                warn!(%persona_uid, cluster_idx = ci,
                    candidate_count = selection.candidate_count,
                    "簇 {} 无有效候选，触发降级", ci);
                self.push_degraded_cluster(
                    persona_uid,
                    &cluster_l1,
                    &cluster_l1_ids,
                    &mut batch,
                    &mut all_l1_ids,
                );
                continue;
            }

            // 阶段间节流：避免两连发触发远程 API 速率限制
            crate::llm_gate::inter_llm_delay(
                self.config.cluster_delay_ms,
                &format!("L2 候选→展开 cluster={ci}"),
            )
            .await;

            // ===== 阶段 2：字段展开（质量与关系）=====
            let candidate_block = format_candidate_block(&selection.selected);
            let candidate_count = selection.selected.len();
            let expansion_prompt = if context_docs.is_empty() {
                build_event_extraction_prompt_for_persona(
                    &candidate_block,
                    candidate_count,
                    &formatted,
                    &persona_name,
                    other_name,
                )
            } else {
                debug!(
                    %persona_uid,
                    cluster_idx = ci,
                    context_doc_count = context_docs.len(),
                    "注入 CompositeIndex 补充上下文"
                );
                build_event_extraction_prompt_with_context_for_persona(
                    &candidate_block,
                    candidate_count,
                    &formatted,
                    &context_docs,
                    &persona_name,
                    other_name,
                )
            };

            let expansion_request = self.build_request(expansion_prompt);
            let (parsed_events, relations) = match self.llm.chat(&expansion_request).await {
                Ok(raw) => {
                    debug!(%persona_uid, cluster_idx = ci,
                        len = raw.chars().count(),
                        "展开返回 {} 字符（原始响应不记录）", raw.chars().count());
                    match Self::parse_event_response(&raw) {
                        Ok(parsed) => {
                            // 关系只在事件数与候选数一致时可用（按位置映射，不错连边）
                            let relations = if parsed.events.len() == candidate_count {
                                parsed.relations
                            } else {
                                None
                            };
                            (parsed.events, relations)
                        }
                        Err(_) => {
                            warn!(%persona_uid, cluster_idx = ci,
                                "簇 {} 展开解析失败，候选全部走 fallback", ci);
                            (Vec::new(), None)
                        }
                    }
                }
                Err(e) => {
                    warn!(%persona_uid, cluster_idx = ci, error=%e,
                        "簇 {} 展开调用失败，候选全部走 fallback", ci);
                    (Vec::new(), None)
                }
            };

            // 展开映射：每条选中候选都落一条事件，缺失的用候选骨架合成
            let (expanded, expansion_fallback) = map_expansion(&selection.selected, parsed_events);

            candidate_total += selection.candidate_count;
            selected_total += candidate_count;
            dropped_invalid_total += selection.dropped_invalid;
            dropped_duplicate_total += selection.dropped_duplicate;
            dropped_cap_total += selection.dropped_cap;
            expansion_fallback_total += expansion_fallback;
            debug!(
                %persona_uid,
                cluster_idx = ci,
                candidate_count = selection.candidate_count,
                selected_count = candidate_count,
                dropped_invalid = selection.dropped_invalid,
                dropped_duplicate = selection.dropped_duplicate,
                dropped_cap = selection.dropped_cap,
                expansion_fallback,
                "事件候选轨迹"
            );

            // 时间范围（按发生时间；L1Item.occurred_at 已是有效值）
            let time_range = (
                cluster
                    .l1_items
                    .first()
                    .map(|i| i.occurred_at)
                    .unwrap_or(now),
                cluster
                    .l1_items
                    .last()
                    .map(|i| i.occurred_at)
                    .unwrap_or(now),
            );

            // 情境强度
            let avg_situation: Option<i32> = {
                let values: Vec<i32> = cluster_l1
                    .iter()
                    .filter_map(|l1| l1.situation_strength)
                    .collect();
                if values.is_empty() {
                    None
                } else {
                    Some(values.iter().sum::<i32>() / values.len() as i32)
                }
            };

            // 构建 MemoryEvent 并累积到批次。
            // batch_index_by_position 与"展开后事件数组"等长、逐位置记录事件在
            // batch.events 中的下标：相似度去重跳过的位置保持 None，
            // 供 relations 按展开输出位置正确映射（见 `map_cluster_relations`，
            // 避免压缩后的批次下标把关系连到错误事件）。
            let mut batch_index_by_position: Vec<Option<usize>> = vec![None; expanded.len()];
            for (position, ej) in expanded.into_iter().enumerate() {
                let mut event = Self::build_event(
                    persona_uid,
                    ej,
                    time_range.0,
                    time_range.1,
                    now,
                    avg_situation,
                );

                // v1.5 相似度去重：与 persona 最近已有事件比对，
                // 近似重复（相似度 ≥ 阈值）的事件不保存（不重复入库）。
                if !dedup_pool.is_empty()
                    && dedup_pool.iter().any(|existing| {
                        event_text_similarity(&event, existing)
                            >= self.config.l2_similarity_threshold
                    })
                {
                    dedup_skipped += 1;
                    debug!(
                        %persona_uid,
                        title = %event.title,
                        threshold = self.config.l2_similarity_threshold,
                        "L2 相似度去重：与已有事件近似重复，跳过保存"
                    );
                    continue;
                }

                // paraphrase
                if let Some(ref attitude) = event.attitude
                    && !attitude.trim().is_empty()
                {
                    let context = format!("{} {}", event.title, event.summary);
                    let paraphrase =
                        generate_paraphrase(self.llm, attitude, &context, &self.config.paraphrase)
                            .await;
                    event.paraphrase = paraphrase;
                }

                // 累积事件与来源（写入由循环结束后的单事务完成）
                let batch_index = batch.events.len();
                batch.events.push(event);
                batch_index_by_position[position] = Some(batch_index);

                // event_sources：簇内每条 L1 对该事件等权
                for l1 in &cluster_l1 {
                    let weight = 1.0 / cluster_size as f64;
                    batch.sources.push((batch_index, l1.id, weight));
                }
            }

            // 收集事件关系（按展开输出位置映射到批次下标；
            // 端点被相似度去重跳过的关系丢弃，不错误连边）。
            let batch_position_count = batch_index_by_position.iter().flatten().count();
            if let Some(ref rels) = relations
                && !rels.is_empty()
                && batch_position_count >= 2
            {
                let mapped =
                    Self::map_cluster_relations(rels, &batch_index_by_position, persona_uid, ci);
                let mapped_count = mapped.len();
                batch.relations.extend(mapped);
                debug!(
                    %persona_uid,
                    cluster_idx = ci,
                    mapped_relation_count = mapped_count,
                    "事件关系映射完成（随批次统一写入）"
                );
            }

            all_l1_ids.extend(cluster_l1_ids);
            debug!(%persona_uid, cluster_idx = ci, cluster_size, "簇 {} 处理完成", ci);

            // 请求间节流（v1.4 抽象，L1/L2 共用）：避免触发远程 API 速率限制。
            // 实现见 `crate::llm_gate::inter_llm_delay`（delay=0 时跳过）。
            crate::llm_gate::inter_llm_delay(
                self.config.cluster_delay_ms,
                &format!("L2 簇间 cluster={ci}"),
            )
            .await;
        }

        // 5. 单事务写入批次（事件 + 来源 + 关系 + L1 吸收标记）。
        // 任一环节失败整体回滚并上抛：上层重试不会留下半批数据。
        let absorbed_l1_count = all_l1_ids.len();
        batch.absorbed_l1_ids = all_l1_ids;

        let event_ids = self.storage.save_event_batch(&batch).await.map_err(|e| {
            error!(%persona_uid, error = %e, "事件批次写入失败（整体回滚）");
            RamariaError::storage(format!("写入事件批次失败: {e}"))
        })?;

        info!(
            %persona_uid,
            event_count = batch.events.len(),
            source_count = batch.sources.len(),
            relation_count = batch.relations.len(),
            absorbed_l1_count,
            "事件批次写入完成（单事务）"
        );

        // 用返回 id 回填事件（顺序与 batch.events 一致）
        let mut all_events = batch.events;
        debug_assert_eq!(
            all_events.len(),
            event_ids.len(),
            "批次返回 id 数应与事件数一致"
        );
        for (event, id) in all_events.iter_mut().zip(event_ids.iter()) {
            event.id = *id;
        }

        // 5.5 无产出登记指纹（v1.5）：
        // 全部簇均未产出事件时登记 L1 集合指纹，下次同集合直接跳过。
        self.record_fingerprint_if_no_output(persona_uid, &fingerprint, all_events.len())
            .await;

        info!(
            %persona_uid,
            event_count = all_events.len(),
            absorbed_l1 = absorbed_l1_count,
            dedup_skipped,
            candidate_total,
            selected_total,
            dropped_total = dropped_invalid_total + dropped_duplicate_total + dropped_cap_total,
            expansion_fallback_total,
            truncated_events = dropped_cap_total,
            "事件提取完成"
        );

        Ok(all_events)
    }

    // =========================================================
    // 单簇辅助
    // =========================================================

    /// 构造事件提取的非流式请求（system_prompt 留空，指令全部放 user 消息）。
    fn build_request(&self, user_message: String) -> ChatRequest {
        ChatRequest {
            system_prompt: String::new(),
            memory_context: None,
            history: vec![],
            user_message,
            temperature: self.config.temperature,
            max_tokens: self.config.max_tokens,
            request_id: Uuid::new_v4(),
            template_version: crate::prompt::PROMPT_TEMPLATE_VERSION.to_string(),
            enable_thinking: None,
        }
    }

    /// 将单簇降级事件与其来源累积进批次（纯内存，不写库）。
    ///
    /// 用于候选枚举调用失败、解析失败或没有有效候选的簇。
    fn push_degraded_cluster(
        &self,
        persona_uid: &str,
        cluster_l1: &[&MemoryL1],
        cluster_l1_ids: &[Uuid],
        batch: &mut EventBatchWrite,
        all_l1_ids: &mut Vec<Uuid>,
    ) {
        let (degraded_event, degraded_sources) = self.degrade_cluster(persona_uid, cluster_l1);
        let batch_index = batch.events.len();
        batch.events.push(degraded_event);
        for (l1_id, weight) in degraded_sources {
            batch.sources.push((batch_index, l1_id, weight));
        }
        all_l1_ids.extend(cluster_l1_ids.iter().copied());
    }
}
